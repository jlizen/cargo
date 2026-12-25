//! Restrict updates to locked versions and eligible downstream releases.

use cargo_util::collections::HashSet;

use super::{
    OverlayEligibility, OverlayUpdates, PackageRegistry, PreviousVersions, check_overlay,
    matches_overlay_requirement, overlay_match_mode, query_with_context,
};
use crate::resolver::Resolve;
use crate::sources::IndexSummary;
use crate::sources::config::{OverlayQuery, OverlayRegistry};
use crate::sources::source::{OverlaySelection, QueryKind, Source};
use crate::util::{CargoResult, OptVersionReq, VersionReqMatchMode, is_overlay_update};
use crate::workspace::{Dependency, PackageId, SourceId};

/// Whether `--overlay-only` restricts resolution for this dependency.
pub(super) enum OverlayRestriction {
    /// Only consider matching locked releases and newer overlays of their bases.
    Restricted,
    /// No locked version satisfies the requirement. Resolve normally.
    Unrestricted,
}

// Keep the locked release as a fallback even if the tag has changed.
fn allows_update(
    locked: PackageId,
    candidate: PackageId,
    selection: Option<OverlaySelection>,
) -> bool {
    candidate == locked
        || (selection.is_some_and(|s| s.matches(candidate.version()))
            && is_overlay_update(candidate.version(), locked.version()))
}

impl PackageRegistry<'_> {
    /// Keep previously selected overlays eligible without locking them.
    pub(crate) fn retain_overlays(
        &mut self,
        ids: impl Iterator<Item = PackageId>,
        previous: &Resolve,
    ) {
        self.overlay_updates = OverlayUpdates::Retain(PreviousVersions::new(ids, previous));
    }

    /// Limit `--overlay-only` to the upstream versions in the lockfile.
    pub(crate) fn prepare_overlay_update(
        &mut self,
        targets: &mut HashSet<PackageId>,
        previous: &Resolve,
        recursive: bool,
    ) -> CargoResult<()> {
        // Git revisions can change without a version bump, and path dependencies
        // have no other versions to select.
        targets.retain(|id| id.source_id().is_registry() && previous.contains(id));
        let overlays = previous.overlays();
        if recursive || !overlays.is_empty() {
            // Refresh the original index to catch collisions even when the parent is locked.
            self.add_sources(targets.iter().map(|id| {
                overlays
                    .get(id)
                    .copied()
                    .unwrap_or(id.source_id())
                    .without_precise()
            }))?;
        }
        if !overlays.is_empty() {
            if self.gctx.cli_unstable().advertised_overlay_registry {
                let sources = targets.iter().filter_map(|id| overlays.get(id));
                self.discover_overlay_registries(sources.map(|id| id.without_precise()))?;
            }
            // Keep unauthorized overlays locked so replay reports the missing registry
            // instead of silently switching to an upstream release.
            targets.retain(|id| match overlays.get(id) {
                Some(&primary) => {
                    self.source_config.overlay_provider(primary).map(|p| p.id)
                        == Some(id.source_id())
                }
                None => true,
            });
        }
        self.overlay_updates =
            OverlayUpdates::OverlayOnly(PreviousVersions::new(targets.iter().copied(), previous));
        Ok(())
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

    /// Query for locked versions and newer overlays of their upstream bases.
    pub(super) async fn query_same_source_updates(
        &self,
        source: &dyn Source,
        dep: &Dependency,
        previous: &[PackageId],
        f: &mut dyn FnMut(IndexSummary),
    ) -> CargoResult<()> {
        let mode = VersionReqMatchMode::Overlay;
        // Resolve normally if an overlay requires a version absent from the lockfile.
        if !previous.iter().any(|&locked| dep.matches_id(locked, mode)) {
            return query_with_context(source, dep, QueryKind::Exact, f).await;
        }

        let selection = self
            .source_config
            .resolve_overlay_selection(source, OverlayQuery::UpdateLocked)
            .await?;
        // Query each range separately so the index can skip parsing unrelated versions.
        let mut query = dep.clone();
        let mut seen = HashSet::default();
        for locked in previous {
            query.set_version_req(OptVersionReq::overlay_candidates(locked.version()));
            query_with_context(source, &query, QueryKind::Exact, &mut |summary| {
                let id = summary.package_id();
                if !dep.matches_id(id, mode) || !allows_update(*locked, id, selection) {
                    return;
                }
                // Skip candidates already returned by another range.
                // With one locked version, avoid allocating `seen` entirely.
                if previous.len() > 1 && !seen.insert(id) {
                    return;
                }
                f(summary);
            })
            .await?;
        }
        Ok(())
    }

    /// Include compatible locked overlays omitted by the ordinary dependency query.
    pub(super) async fn query_with_locked_overlays(
        &self,
        source: &dyn Source,
        dep: &Dependency,
        locked_overlays: &[PackageId],
        f: &mut dyn FnMut(IndexSummary),
    ) -> CargoResult<()> {
        // Avoid querying overlays already returned by the source.
        let mut missing = locked_overlays.to_vec();
        query_with_context(source, dep, QueryKind::Exact, &mut |summary| {
            missing.retain(|id| *id != summary.package_id());
            f(summary);
        })
        .await?;

        if !missing.is_empty() {
            let selection = self
                .source_config
                .resolve_overlay_selection(source, OverlayQuery::UpdateLocked)
                .await?;
            missing.retain(|id| selection.is_some_and(|s| s.matches(id.version())));
        }

        let mode = self.gctx.version_req_match_mode();
        for id in missing {
            if !dep.matches_id(id, mode) {
                continue;
            }

            let mut exact = dep.clone();
            exact.lock_to(id, mode);
            query_with_context(source, &exact, QueryKind::Exact, f).await?;
        }
        Ok(())
    }

    /// Offer each locked release and newer overlays of the same upstream version.
    pub(super) async fn query_overlay_updates(
        &self,
        provider: OverlayRegistry,
        dep: &Dependency,
        primary: &dyn Source,
        previous: &[PackageId],
        f: &mut dyn FnMut(IndexSummary),
    ) -> CargoResult<OverlayRestriction> {
        let mut query = Dependency::parse(dep.package_name(), None, provider.id)?;
        let mut update = OverlayRestriction::Unrestricted;
        let mut seen = HashSet::default();
        for &locked in previous {
            if (locked.source_id() != dep.source_id() && locked.source_id() != provider.id)
                || !matches_overlay_requirement(dep, locked)
            {
                continue;
            }
            update = OverlayRestriction::Restricted;
            // Keep the original release as a fallback until an overlay is adopted.
            if locked.source_id() == dep.source_id() {
                let mut exact = dep.clone();
                exact.lock_to(locked, overlay_match_mode(dep, locked));
                query_with_context(primary, &exact, QueryKind::Exact, f).await?;
                // A primary prerelease selected with `--precise` is not an overlay base.
                if !locked.version().pre.is_empty() {
                    continue;
                }
            }

            query.set_version_req(OptVersionReq::overlay_candidates(locked.version()));
            for entry in self
                .query_overlay_registry(&query, QueryKind::Exact)
                .await?
            {
                let id = entry.package_id();
                if !allows_update(locked, id, Some(provider.selection)) {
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
}
