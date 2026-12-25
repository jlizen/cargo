//! Resolve overlays and record their upstream registries in the lockfile.

use super::{InternedString, Kind, LockedMap, PackageRegistry, query_with_context};
use crate::context::OverlayMode;
use crate::resolver::Resolve;
use crate::sources::IndexSummary;
use crate::sources::source::{QueryKind, Source};
use crate::util::{
    CanonicalUrl, CargoResult, OptVersionReq, VersionReqMatchMode, is_overlay, is_overlay_update,
    upstream_version,
};
use crate::workspace::{Dependency, PackageId, SourceId, Summary};
use cargo_util::collections::{HashMap, HashSet, IndexMap};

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

fn retain_compatible_overlays(dep: &Dependency, entries: &mut Vec<IndexSummary>) {
    // Use the declared requirement so a lock on the current release allows updates.
    let req = match dep.version_req() {
        OptVersionReq::Locked(_, req) | OptVersionReq::Precise(_, req) => {
            &OptVersionReq::Req(req.clone())
        }
        req => req,
    };
    entries.retain(|entry| {
        let id = entry.package_id();
        req.matches(id.version(), overlay_match_mode(dep, id))
    });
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

/// Whether `--overlay-only` restricts resolution for this dependency.
enum OverlayUpdate {
    /// Only consider matching locked releases and newer overlays of their bases.
    Restricted,
    /// No locked version satisfies the requirement. Resolve normally.
    Unrestricted,
}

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

    /// Unlock only packages covered by the configured overlay registry.
    pub(crate) fn prepare_overlay_update(
        &mut self,
        targets: &mut HashSet<PackageId>,
        previous: &Resolve,
    ) -> CargoResult<()> {
        let overlays = previous.overlays();
        let primary = |id: &PackageId| {
            overlays
                .get(id)
                .copied()
                .unwrap_or(id.source_id())
                .without_precise()
        };
        if self.gctx.cli_unstable().advertised_overlay_registry {
            let locked = targets.iter().filter(|id| previous.contains(id));
            self.discover_overlay_registries(locked.map(primary))?;
        }
        targets.retain(|id| {
            if !previous.contains(id) {
                return false;
            }
            let source = id.source_id();
            match overlays.get(id) {
                // For a locked overlay, check that `overlay-with` still points to its source.
                Some(&primary) => self.source_config.overlay_provider(primary) == Some(source),
                // Without `overlay-of`, only stable releases can serve as bases.
                None => {
                    id.version().pre.is_empty()
                        && self.source_config.overlay_provider(source).is_some()
                }
            }
        });
        for &id in targets.iter() {
            self.overlay_only.entry(id.name()).or_default().push(id);
        }
        // Refresh the original index to catch new collisions even when the parent is locked.
        self.add_sources(targets.iter().map(primary))
    }

    /// Discover the advertised overlay registry for each distinct source.
    fn discover_overlay_registries(
        &self,
        sources: impl Iterator<Item = SourceId>,
    ) -> CargoResult<()> {
        for source in sources.collect::<HashSet<_>>() {
            if self.source_config.should_discover_overlay(source) {
                crate::util::block_on(self.read_overlay_advertisement(source))?;
            }
        }
        Ok(())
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
    async fn resolve_overlay_provider(&self, primary: SourceId) -> CargoResult<Option<SourceId>> {
        if self.source_config.should_discover_overlay(primary) {
            self.read_overlay_advertisement(primary).await?;
        }
        Ok(self.source_config.overlay_provider(primary))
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

    /// Keep locked revisions separate from those eligible for a manual update.
    pub(crate) fn register_previous_overlays(
        &mut self,
        previous: Option<&Resolve>,
        keep: &dyn Fn(&PackageId) -> bool,
    ) {
        self.locked_overlays.clear();
        self.retained_overlays.clear();
        let Some(previous) = previous else {
            return;
        };
        for (&id, &primary) in previous.overlays() {
            // Check the source pair at query time. The registry may still need
            // discovery, or the manifest may have dropped this dependency.
            let entries = if keep(&id) {
                &mut self.locked_overlays
            } else if self.overlay_only.is_empty() {
                &mut self.retained_overlays
            } else {
                continue;
            };
            entries.entry(id.name()).or_default().push((id, primary));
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
                if self.source_config.overlay_provider(primary) != Some(id.source_id()) {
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
        // Let locked builds reuse the primary index's cached advertisement.
        let primary = primary.with_locked_precise();
        anyhow::ensure!(
            is_overlay(id.version())
                && self.resolve_overlay_provider(primary).await? == Some(id.source_id()),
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
        provider_id: Option<SourceId>,
        dep: &Dependency,
        primary: &dyn Source,
        version: &semver::Version,
    ) -> CargoResult<IndexSummary> {
        let name = dep.package_name();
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

    /// Suggest available downstream releases in manual mode.
    pub(crate) fn should_suggest_overlays(&self) -> bool {
        self.source_config.overlay_mode() == Some(OverlayMode::Manual)
            && self.overlay_only.is_empty()
    }

    /// Suggest the newest overlay allowed by every dependency on each package.
    pub(crate) async fn available_overlays(
        &self,
        resolve: &Resolve,
        ids: impl Iterator<Item = PackageId>,
    ) -> Vec<(PackageId, &'static semver::Version)> {
        let mut candidates = IndexMap::default();
        for id in ids {
            if let Some(updates) = self.newer_overlays(resolve, id).await {
                candidates.insert(id, updates);
            }
        }
        if candidates.is_empty() {
            return Vec::new();
        }

        // Each dependency on the same package can rule out different revisions.
        for (id, deps) in resolve
            .iter()
            .flat_map(|pkg| resolve.deps_not_replaced(pkg))
        {
            let Some((_, entries)) = candidates.get_mut(&id) else {
                continue;
            };
            for dep in deps {
                retain_compatible_overlays(dep, entries);
            }
        }

        let mut suggestions = Vec::new();
        for (id, (primary, entries)) in candidates {
            if let Some(version) = self.latest_eligible_overlay(primary, entries).await {
                suggestions.push((id, version));
            }
        }
        suggestions
    }

    async fn newer_overlays(
        &self,
        resolve: &Resolve,
        id: PackageId,
    ) -> Option<(SourceId, Vec<IndexSummary>)> {
        let primary = match resolve.overlays().get(&id) {
            Some(&primary) => primary,
            None if id.version().pre.is_empty() => id.source_id(),
            None => return None,
        };
        let provider = self.source_config.overlay_provider(primary)?;
        let mut query = Dependency::parse(id.name(), None, provider).ok()?;
        query.set_version_req(OptVersionReq::overlay_candidates(id.version()));
        // A failed lookup for a suggestion should not prevent an upstream build.
        let mut entries = self
            .query_overlay_registry(&query, QueryKind::Exact)
            .await
            .ok()?;
        entries.retain(|entry| {
            let version = entry.package_id().version();
            matches!(entry, IndexSummary::Candidate(_))
                && version != id.version()
                && is_overlay_update(version, id.version())
        });
        (!entries.is_empty()).then_some((primary, entries))
    }

    async fn latest_eligible_overlay(
        &self,
        primary: SourceId,
        mut entries: Vec<IndexSummary>,
    ) -> Option<&'static semver::Version> {
        let name = entries.first()?.package_id().name();
        let source = self.sources.borrow().get(primary)?.clone();
        let dep = Dependency::parse(name, None, primary).ok()?;
        entries.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.package_id().version()));
        for entry in entries {
            if let OverlayEligibility::Eligible =
                check_overlay(self, &*source, &dep, &entry).await.ok()?
            {
                return Some(entry.package_id().version());
            }
        }
        None
    }

    /// Offer each locked release and newer overlays of the same upstream version.
    async fn query_overlay_updates(
        &self,
        provider_id: SourceId,
        dep: &Dependency,
        primary: &dyn Source,
        previous: &[PackageId],
        f: &mut dyn FnMut(IndexSummary),
    ) -> CargoResult<OverlayUpdate> {
        let mut query = Dependency::parse(dep.package_name(), None, provider_id)?;
        let mut update = OverlayUpdate::Unrestricted;
        let mut seen = HashSet::default();
        for &locked in previous {
            if !matches_overlay_requirement(dep, locked) {
                continue;
            }
            update = OverlayUpdate::Restricted;
            // Keep the original release as a fallback until an overlay is adopted.
            if locked.source_id() == dep.source_id() {
                let mut exact = dep.clone();
                exact.lock_to(locked, VersionReqMatchMode::Default);
                query_with_context(primary, &exact, QueryKind::Exact, f).await?;
            }

            query.set_version_req(OptVersionReq::overlay_candidates(locked.version()));
            for entry in self
                .query_overlay_registry(&query, QueryKind::Exact)
                .await?
            {
                let id = entry.package_id();
                if !is_overlay_update(id.version(), locked.version()) {
                    continue;
                }
                if id == locked {
                    self.check_locked_overlay(dep.source_id(), &entry).await?;
                } else if !matches!(
                    check_overlay(self, primary, dep, &entry).await?,
                    OverlayEligibility::Eligible
                ) {
                    continue;
                }
                // A locked base and its overlay can yield the same candidate.
                if previous.len() > 1 && !seen.insert(id) {
                    continue;
                }
                f(entry);
            }
        }
        Ok(update)
    }

    /// Query both registries for compatible releases and let the resolver select one.
    pub(super) async fn query_with_overlays(
        &self,
        dep: &Dependency,
        primary: &dyn Source,
        f: &mut dyn FnMut(IndexSummary),
    ) -> CargoResult<()> {
        let provider = self.resolve_overlay_provider(dep.source_id()).await?;
        if let Some(version) = self.precise_overlay_for(dep) {
            let entry = self
                .query_precise_with_overlays(provider, dep, primary, version)
                .await?;
            f(entry);
            return Ok(());
        }

        let Some(provider_id) = provider else {
            return query_with_context(primary, dep, QueryKind::Exact, f).await;
        };

        if let Some(previous) = self.overlay_only.get(&dep.package_name()) {
            match self
                .query_overlay_updates(provider_id, dep, primary, previous, f)
                .await?
            {
                OverlayUpdate::Restricted => return Ok(()),
                OverlayUpdate::Unrestricted => {}
            }
        }

        // Forward primary candidates directly. Overlays need additional
        // checks before we can pass them to the resolver.
        query_with_context(primary, dep, QueryKind::Exact, f).await?;
        let name = dep.package_name();
        let pinned = dep.version_req().is_overlay_pin();
        let restrict_to = match self
            .source_config
            .overlay_mode()
            .unwrap_or(OverlayMode::Auto)
        {
            OverlayMode::Auto => None,
            OverlayMode::Manual if pinned => None,
            OverlayMode::Manual => {
                // Keep locked overlays eligible without opting into newer revisions.
                let Some(ids) = self.retained_overlays.get(&name) else {
                    return Ok(());
                };
                Some(ids)
            }
        };

        let query = if pinned {
            dep.clone().map_source(dep.source_id(), provider_id)
        } else {
            Dependency::parse(name, None, provider_id)?
        };
        let overlays = self
            .query_overlay_registry(&query, QueryKind::Exact)
            .await?;
        for entry in overlays {
            if restrict_to.is_some_and(|ids| !ids.contains(&(entry.package_id(), dep.source_id())))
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
