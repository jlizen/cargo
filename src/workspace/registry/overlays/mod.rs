//! Resolve overlays and record their upstream registries in the lockfile.

mod diagnostics;
mod updates;

use super::{InternedString, Kind, LockedMap, PackageRegistry, query_with_context};
use crate::context::OverlayMode;
use crate::resolver::Resolve;
use crate::sources::IndexSummary;
use crate::sources::config::OverlayRegistry;
use crate::sources::source::{QueryKind, Source};
use crate::util::{
    CanonicalUrl, CargoResult, OptVersionReq, VersionReqMatchMode, is_overlay, upstream_version,
};
use crate::workspace::{Dependency, PackageId, SourceId, Summary};
use cargo_util::collections::{HashMap, HashSet};

/// How an update uses the previous lockfile when querying for overlays.
pub(super) enum OverlayUpdates {
    /// Use ordinary resolution, including any overlays the source selects automatically.
    Normal,
    /// Keep locked overlays eligible alongside ordinary update candidates.
    Retain(PreviousVersions),
    /// When a locked version matches, allow only it and newer overlays of its base.
    OverlayOnly(PreviousVersions),
}

/// Versions from the previous lockfile, grouped by source and name.
pub(super) struct PreviousVersions(HashMap<(SourceId, InternedString), Vec<PackageId>>);

impl PreviousVersions {
    fn new(ids: impl Iterator<Item = PackageId>, previous: &Resolve) -> Self {
        let mut versions = HashMap::default();
        for id in ids {
            let primary = previous
                .overlays()
                .get(&id)
                .copied()
                .unwrap_or(id.source_id());
            versions
                .entry((primary, id.name()))
                .or_insert_with(Vec::new)
                .push(id);
        }
        Self(versions)
    }

    fn for_dependency(&self, dep: &Dependency) -> Option<&[PackageId]> {
        self.0
            .get(&(dep.source_id(), dep.package_name()))
            .map(Vec::as_slice)
    }
}

// Group by crate name to narrow the search when the caller only has a
// Dependency and doesn't yet know the provider's PackageId.
pub(super) type LockedOverlays = HashMap<InternedString, Vec<(PackageId, SourceId)>>;

/// Lock a package's dependencies, including overlays selected by a previous resolution.
pub(super) fn lock(
    locked: &LockedMap,
    patches: &HashMap<CanonicalUrl, Vec<PackageId>>,
    overlays: &LockedOverlays,
    mut summary: Summary,
    mode: VersionReqMatchMode,
) -> Summary {
    if overlays.is_empty() {
        return super::lock(locked, patches, summary, mode);
    }

    // Make extra passes over dependencies to keep unstable overlay logic
    // out of `super::lock`.
    let id = summary.package_id();
    let deps = locked
        .get(&(id.source_id(), id.name()))
        .and_then(|entries| entries.iter().find(|(candidate, _)| *candidate == id));

    if let Some((_, deps)) = deps
        && deps.iter().any(|id| overlays.contains_key(&id.name()))
    {
        // Pin the recorded overlay before ordinary locking can select an upstream fallback.
        summary = summary.map_dependencies(|mut dep| {
            if let Some(&id) = deps.iter().find(|&&id| matches_overlay(overlays, &dep, id)) {
                dep.lock_version(id.version(), overlay_match_mode(&dep, id));
            }
            dep
        });
    }

    let summary = super::lock(locked, patches, summary, mode);
    if summary.dependencies().iter().all(Dependency::is_locked) {
        return summary;
    }

    // A new dependency or an installed binary can reuse an overlay locked elsewhere.
    summary.map_dependencies(|mut dep| {
        if !dep.is_locked()
            && let Some((id, _)) = find_locked_overlay_for(overlays, &dep)
        {
            dep.lock_version(id.version(), overlay_match_mode(&dep, id));
        }
        dep
    })
}

fn find_locked_overlay_for(
    overlays: &LockedOverlays,
    dep: &Dependency,
) -> Option<(PackageId, SourceId)> {
    overlays
        .get(&dep.package_name())?
        .iter()
        .copied()
        .find(|&(id, primary)| primary == dep.source_id() && matches_overlay_requirement(dep, id))
}

fn matches_overlay(overlays: &LockedOverlays, dep: &Dependency, id: PackageId) -> bool {
    overlays
        .get(&id.name())
        .is_some_and(|entries| entries.contains(&(id, dep.source_id())))
        && matches_overlay_requirement(dep, id)
}

// A prerelease from the primary registry follows ordinary prerelease
// matching rules, even if it uses the overlay prefix.
fn overlay_match_mode(dep: &Dependency, id: PackageId) -> VersionReqMatchMode {
    if dep.source_id() == id.source_id() {
        VersionReqMatchMode::Prerelease
    } else {
        VersionReqMatchMode::Overlay
    }
}

fn matches_overlay_requirement(dep: &Dependency, id: PackageId) -> bool {
    dep.matches_ignoring_source(id, overlay_match_mode(dep, id))
}

async fn has_upstream_base(primary: &dyn Source, base: &Dependency) -> CargoResult<bool> {
    // An overlay can replace a yanked or unavailable release.
    let entries = primary.query_vec(base, QueryKind::RejectedVersions).await?;
    Ok(entries.iter().any(|entry| {
        matches!(
            entry,
            IndexSummary::Candidate(_) | IndexSummary::Yanked(_) | IndexSummary::Unavailable(_)
        )
    }))
}

#[derive(PartialEq, Eq)]
enum OverlayEligibility {
    Eligible,
    Ineligible,
    // Ordinary resolution skips collisions, but `--precise` reports them.
    Collision,
}

async fn check_overlay(
    registry: &PackageRegistry<'_>,
    primary: &dyn Source,
    dep: &Dependency,
    entry: &IndexSummary,
) -> CargoResult<OverlayEligibility> {
    let IndexSummary::Candidate(summary) = entry else {
        return Ok(OverlayEligibility::Ineligible);
    };
    let id = summary.package_id();
    if !is_overlay(id.version()) || !matches_overlay_requirement(dep, id) {
        return Ok(OverlayEligibility::Ineligible);
    }

    // Keep the base and collision checks separate for simplicity while overlays
    // are unstable, even if this means scanning the crate's version list twice.
    let mut exact = dep.clone();
    exact.set_version_req(OptVersionReq::exact(&upstream_version(id.version())));
    if !has_upstream_base(primary, &exact).await? {
        return Ok(OverlayEligibility::Ineligible);
    }

    // The original query may have excluded this version as a prerelease.
    exact.set_version_req(OptVersionReq::exact(id.version()));
    if is_published(primary, &exact).await? {
        return Ok(OverlayEligibility::Collision);
    }
    let Some(forks) = registry
        .collect_pinned_forks(dep.source_id(), entry)
        .await?
    else {
        return Ok(OverlayEligibility::Ineligible);
    };
    for mut fork in forks {
        fork.set_source_id(dep.source_id());
        if is_published(primary, &fork).await? {
            return Ok(OverlayEligibility::Ineligible);
        }
    }
    Ok(OverlayEligibility::Eligible)
}

async fn is_published(source: &dyn Source, exact: &Dependency) -> CargoResult<bool> {
    let entries = source.query_vec(exact, QueryKind::RejectedVersions).await?;
    Ok(!entries.is_empty())
}

impl PackageRegistry<'_> {
    /// Follow exact fork pins until a dependency returns to the primary registry.
    /// Return `None` if a release refers to a third registry or an invalid fork.
    async fn collect_pinned_forks(
        &self,
        primary: SourceId,
        entry: &IndexSummary,
    ) -> CargoResult<Option<HashSet<Dependency>>> {
        // Check pins before feature selection to keep this out of the resolver.
        // An unused optional dependency can therefore disqualify an overlay.
        let mut forks = HashSet::default();
        let mut pending = vec![entry.clone()];
        while let Some(entry) = pending.pop() {
            let IndexSummary::Candidate(summary) = entry else {
                continue;
            };
            for dep in summary.dependencies() {
                if !dep.is_transitive() || dep.source_id() == primary {
                    continue;
                }
                if dep.source_id() != summary.source_id() || !dep.version_req().is_overlay_pin() {
                    return Ok(None);
                }
                if forks.insert(dep.clone()) {
                    pending.extend(self.query_overlay_registry(dep, QueryKind::Exact).await?);
                }
            }
        }
        Ok(Some(forks))
    }

    pub(super) async fn check_locked_overlay(
        &self,
        primary: SourceId,
        entry: &IndexSummary,
    ) -> CargoResult<()> {
        // Later upstream collisions do not invalidate a locked overlay or its forks.
        anyhow::ensure!(
            self.collect_pinned_forks(primary, entry).await?.is_some(),
            "locked overlay `{}` must use upstream dependencies or pin forks to exact downstream versions",
            entry.package_id()
        );
        Ok(())
    }

    /// Resolve the packaged lockfile without the publisher's overlay registry.
    pub(crate) fn disable_overlay_registry(&mut self) {
        self.source_config.disable_overlay_registry();
    }

    async fn read_overlay_advertisement(&self, primary: SourceId) -> CargoResult<()> {
        self.ensure_loaded(primary, Kind::Normal)?;
        let source = self.sources.borrow().get(primary).unwrap().clone();
        let url = source
            .registry_config()
            .await?
            .and_then(|cfg| cfg.overlay_with);
        self.source_config.record_advertised_overlay(&*source, url)
    }

    /// Use the same provider for candidate discovery and locked replay.
    async fn resolve_overlay_provider(
        &self,
        primary: SourceId,
    ) -> CargoResult<Option<OverlayRegistry>> {
        if self.source_config.should_discover_overlay(primary) {
            self.read_overlay_advertisement(primary).await?;
        }
        Ok(self.source_config.overlay_provider(primary))
    }

    /// Keep locked revisions separate from those eligible for a manual update.
    pub(crate) fn register_previous_overlays(
        &mut self,
        previous: Option<&Resolve>,
        keep: &dyn Fn(&PackageId) -> bool,
    ) {
        self.locked_overlays.clear();
        let Some(previous) = previous else {
            return;
        };
        for (&id, &primary) in previous.overlays() {
            if keep(&id) {
                // Track all locked overlays without validating their providers yet.
                // The manifest may have dropped this dependency since the lockfile was written.
                self.locked_overlays
                    .entry(id.name())
                    .or_default()
                    .push((id, primary));
            }
        }
    }

    /// Record `overlay-of` for the lockfile. Each dependency names the requested
    /// registry, while the resolved package ID identifies the provider.
    pub(crate) fn record_overlays(&self, resolved: &mut Resolve) {
        if !self.source_config.has_overlay() {
            return;
        }
        // Walk the graph again to keep overlay tracking out of the resolver
        // while the feature is unstable.
        let mut selected = HashMap::default();
        let edges = resolved
            .iter()
            .flat_map(|pkg| resolved.deps_not_replaced(pkg));
        for (id, deps) in edges {
            for dep in deps {
                let primary = dep.source_id();
                // Skip ordinary dependencies, including direct dependencies on the provider.
                if self.source_config.overlay_provider(primary).map(|p| p.id)
                    != Some(id.source_id())
                {
                    continue;
                }
                // An explicit `[patch]` can select the same package from the provider.
                let patches = self.patches_available.get(primary.canonical_url());
                if patches.is_some_and(|ids| ids.contains(&id)) {
                    continue;
                }
                selected.entry(id).or_insert(primary);
                break;
            }
        }
        resolved.set_overlays(selected);
    }

    /// If `dep` is locked to an overlay, return a copy pointing to its provider.
    /// Fail if the configured provider does not match the lockfile.
    pub(super) async fn redirect_locked_overlay(
        &self,
        dep: &Dependency,
    ) -> CargoResult<Option<Dependency>> {
        let Some((id, primary)) = find_locked_overlay_for(&self.locked_overlays, dep) else {
            return Ok(None);
        };
        // Locked builds can reuse a cached advertisement from the primary index.
        let primary = primary.with_locked_precise();
        anyhow::ensure!(
            is_overlay(id.version())
                && self.resolve_overlay_provider(primary).await?.map(|p| p.id)
                    == Some(id.source_id()),
            "locked overlay `{id}` requires `-Zoverlay-registry` or `-Zadvertised-overlay-registry` and a matching `overlay-with` for `{primary}`"
        );
        // Redirect only the query so the dependency retains its declared source for `overlay-of`.
        Ok(Some(dep.clone().map_source(primary, id.source_id())))
    }

    /// Whether a locked overlay satisfies `dep`.
    pub(crate) fn has_locked_overlay_for(&self, dep: &Dependency) -> bool {
        !self.locked_overlays.is_empty()
            && find_locked_overlay_for(&self.locked_overlays, dep).is_some()
    }

    /// Defer `--precise` when the requested version could come from either registry.
    pub(super) fn defer_precise_overlay(&mut self, id: PackageId, source: SourceId) -> SourceId {
        if let Some((_, to)) = source.precise_registry_version(&id.name())
            && is_overlay(to)
        {
            // Keep the upstream index unrestricted for base and collision checks.
            // Like add_sources, keep the first precise request for the registry.
            self.precise_overlay.get_or_insert((id, source));
            return source.without_precise();
        }
        source
    }

    /// Return the `--precise` target if `dep` matches the locked package.
    /// For example, `-p foo@1.2.3` must not constrain `foo = "2"`.
    fn precise_overlay_for(&self, dep: &Dependency) -> Option<&semver::Version> {
        let (locked, source) = self.precise_overlay?;
        if source != dep.source_id() {
            return None;
        }
        let (_, target) = source.precise_registry_version(dep.package_name().as_str())?;
        matches_overlay_requirement(dep, locked).then_some(target)
    }

    async fn query_overlay_registry(
        &self,
        query: &Dependency,
        kind: QueryKind,
    ) -> CargoResult<Vec<IndexSummary>> {
        let id = query.source_id();
        self.ensure_loaded(id, Kind::Normal)?;
        let registry = self.sources.borrow().get(id).unwrap().clone();
        registry.query_vec(query, kind).await
    }

    async fn query_precise_with_overlays(
        &self,
        provider: Option<OverlayRegistry>,
        dep: &Dependency,
        primary: &dyn Source,
        version: &semver::Version,
    ) -> CargoResult<IndexSummary> {
        let name = dep.package_name();
        let provider_id = provider.map(|p| p.id);
        let source = provider_id.unwrap_or(dep.source_id());
        let mut query = Dependency::parse(name, None, source)?;
        let mut req = OptVersionReq::Any;
        req.precise_to(version);
        query.set_version_req(req);

        // Distinguish a missing overlay from an unusable one so we don't
        // silently select the same version from the primary registry.
        let entries = if provider_id.is_some() {
            self.query_overlay_registry(&query, QueryKind::RejectedVersions)
                .await?
        } else {
            Vec::new()
        };
        if entries.is_empty() {
            // The precise query checks the requested version alone. A primary
            // prerelease must also satisfy the original manifest requirement.
            query.set_source_id(dep.source_id());
            let mode = self.gctx.version_req_match_mode();
            for entry in primary.query_vec(&query, QueryKind::Exact).await? {
                if let IndexSummary::Candidate(summary) = &entry {
                    anyhow::ensure!(
                        dep.matches(summary, mode),
                        "`{name}@{version}` does not satisfy `{}`",
                        dep.version_req()
                    );
                    return Ok(entry);
                }
            }
            anyhow::bail!("no matching release for `{name}@{version}`");
        }

        for entry in entries {
            match check_overlay(self, primary, dep, &entry).await? {
                OverlayEligibility::Eligible => return Ok(entry),
                OverlayEligibility::Ineligible => continue,
                OverlayEligibility::Collision => {
                    let version = entry.package_id().version();
                    anyhow::bail!(
                        "`{name}@{version}` exists in both `{}` and `{}`",
                        dep.source_id().url(),
                        entry.package_id().source_id().url()
                    );
                }
            }
        }
        anyhow::bail!("no eligible overlay for `{name}@{version}`")
    }

    /// Resolve an unlocked dependency using the highest-priority overlay source.
    pub(super) async fn query_with_overlays(
        &self,
        source: &dyn Source,
        dep: &Dependency,
        has_patches: bool,
        f: &mut dyn FnMut(IndexSummary),
    ) -> CargoResult<()> {
        // The source handles ordinary `--precise` requests. When either registry
        // could supply the target, `defer_precise_overlay` clears it from the
        // source and saves it for `precise_overlay_for` below.
        if self.gctx.cli_unstable().overlay_registries_enabled()
            && !has_patches
            && source
                .source_id()
                .precise_registry_version(&dep.package_name())
                .is_none()
        {
            let provider = self.resolve_overlay_provider(dep.source_id()).await?;
            if let Some(version) = self.precise_overlay_for(dep) {
                let entry = self
                    .query_precise_with_overlays(provider, dep, source, version)
                    .await?;
                f(entry);
                return Ok(());
            }
            if let Some(provider) = provider {
                return self
                    .query_with_overlay_registry(provider, dep, source, f)
                    .await;
            }
        }
        match &self.overlay_updates {
            OverlayUpdates::Retain(map) if let Some(ids) = map.for_dependency(dep) => {
                self.query_with_locked_overlays(source, dep, ids, f).await
            }
            OverlayUpdates::OverlayOnly(map) if let Some(ids) = map.for_dependency(dep) => {
                self.query_same_source_updates(source, dep, ids, f).await
            }
            // No previous version applies to this query.
            OverlayUpdates::Normal | OverlayUpdates::Retain(_) | OverlayUpdates::OverlayOnly(_) => {
                query_with_context(source, dep, QueryKind::Exact, f).await
            }
        }
    }

    /// Query both registries for compatible releases and let the resolver select one.
    async fn query_with_overlay_registry(
        &self,
        provider: OverlayRegistry,
        dep: &Dependency,
        primary: &dyn Source,
        f: &mut dyn FnMut(IndexSummary),
    ) -> CargoResult<()> {
        if let OverlayUpdates::OverlayOnly(map) = &self.overlay_updates
            && let Some(previous) = map.for_dependency(dep)
        {
            match self
                .query_overlay_updates(provider, dep, primary, previous, f)
                .await?
            {
                updates::OverlayRestriction::Restricted => return Ok(()),
                updates::OverlayRestriction::Unrestricted => {}
            }
        }

        // Forward primary candidates directly. Overlays need additional
        // checks before we can pass them to the resolver.
        query_with_context(primary, dep, QueryKind::Exact, f).await?;
        let name = dep.package_name();
        let pinned = dep.version_req().is_overlay_pin();
        let restrict_to = match provider.mode {
            OverlayMode::Auto => None,
            OverlayMode::Manual if pinned => None,
            OverlayMode::Manual => {
                // Keep locked overlays eligible without opting into newer revisions.
                let OverlayUpdates::Retain(map) = &self.overlay_updates else {
                    return Ok(());
                };
                let Some(ids) = map.for_dependency(dep) else {
                    return Ok(());
                };
                Some(ids)
            }
        };

        let query = if pinned {
            dep.clone().map_source(dep.source_id(), provider.id)
        } else {
            Dependency::parse(name, None, provider.id)?
        };
        let overlays = self
            .query_overlay_registry(&query, QueryKind::Exact)
            .await?;
        for entry in overlays {
            if !provider.selection.matches(entry.package_id().version())
                || restrict_to.is_some_and(|ids| !ids.contains(&entry.package_id()))
            {
                continue;
            }
            if let OverlayEligibility::Eligible = check_overlay(self, primary, dep, &entry).await? {
                f(entry);
            }
        }
        Ok(())
    }
}
