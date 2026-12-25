//! Identify selected and available downstream releases for lockfile reports.

use super::{OverlayEligibility, OverlayUpdates, PackageRegistry, check_overlay};
use crate::context::OverlayMode;
use crate::resolver::Resolve;
use crate::sources::IndexSummary;
use crate::sources::config::{OverlayQuery, OverlayRegistry};
use crate::sources::source::{OverlaySelection, QueryKind};
use crate::util::{OptVersionReq, is_overlay, is_overlay_update};
use crate::workspace::{Dependency, PackageId, SourceId};

impl PackageRegistry<'_> {
    /// Identify releases selected automatically or by `--overlay-only`.
    pub(crate) fn selected_overlay(&self, id: PackageId) -> bool {
        if !self.gctx.cli_unstable().same_source_overlays()
            || !is_overlay(id.version())
            || !id.source_id().is_registry()
        {
            return false;
        }
        let query = if matches!(self.overlay_updates, OverlayUpdates::OverlayOnly(_)) {
            OverlayQuery::UpdateLocked
        } else {
            OverlayQuery::AutoSelect
        };
        self.overlay_selection_for_diagnostics(id, query)
            .is_some_and(|selection| selection.matches(id.version()))
    }

    fn overlay_selection_for_diagnostics(
        &self,
        id: PackageId,
        query: OverlayQuery,
    ) -> Option<OverlaySelection> {
        if self
            .source_config
            .overlay_provider(id.source_id())
            .is_some()
        {
            return None;
        }
        let sources = self.sources.borrow();
        let source = sources.get(id.source_id())?;
        // Leave tag errors to commands that actually select downstream releases.
        crate::util::block_on(
            self.source_config
                .resolve_overlay_selection(source.as_ref(), query),
        )
        .ok()
        .flatten()
    }

    /// Collect downstream releases from the alternatives already
    /// queried for the lockfile report.
    pub(crate) fn available_overlays(
        &self,
        resolve: &Resolve,
        id: PackageId,
        alternatives: &mut Vec<IndexSummary>,
    ) -> Option<(PackageId, Vec<PackageId>)> {
        if !self.gctx.cli_unstable().overlays_enabled()
            || matches!(self.overlay_updates, OverlayUpdates::OverlayOnly(_))
        {
            return None;
        }
        let primary = resolve
            .overlays()
            .get(&id)
            .copied()
            .unwrap_or(id.source_id());
        if let Some(provider) = self.source_config.overlay_provider(primary) {
            return crate::util::block_on(self.available_registry_overlays(id, primary, provider));
        }
        if !self.gctx.cli_unstable().same_source_overlays() {
            return None;
        }

        let is_update = |entry: &IndexSummary| {
            let candidate = entry.package_id();
            matches!(entry, IndexSummary::Candidate(_))
                && candidate.source_id() == id.source_id()
                && candidate.version() != id.version()
                && is_overlay_update(candidate.version(), id.version())
        };
        // Only look up the source policy when there is an overlay to report.
        if !alternatives.iter().any(is_update) {
            return None;
        }
        let selection = self.overlay_selection_for_diagnostics(id, OverlayQuery::Suggest)?;

        // Report overlays separately so they don't also count as "behind latest".
        let candidates: Vec<_> = alternatives
            .extract_if(.., |entry| {
                is_update(entry) && selection.matches(entry.package_id().version())
            })
            .map(|entry| entry.package_id())
            .collect();
        (!candidates.is_empty()).then_some((id, candidates))
    }

    /// Collect valid provider releases for the same report as same-source overlays.
    async fn available_registry_overlays(
        &self,
        id: PackageId,
        primary: SourceId,
        provider: OverlayRegistry,
    ) -> Option<(PackageId, Vec<PackageId>)> {
        if provider.mode != OverlayMode::Manual
            || (id.source_id() == primary && !id.version().pre.is_empty())
        {
            return None;
        }
        let mut query = Dependency::parse(id.name(), None, provider.id).ok()?;
        query.set_version_req(OptVersionReq::overlay_candidates(id.version()));
        // A failed lookup for a suggestion should not prevent an upstream build.
        let entries = self
            .query_overlay_registry(&query, QueryKind::Exact)
            .await
            .ok()?;
        let source = self.sources.borrow().get(primary)?.clone();
        let dep = Dependency::parse(id.name(), None, primary).ok()?;
        let mut candidates = Vec::new();
        for entry in entries {
            let candidate = entry.package_id();
            let version = candidate.version();
            if version != id.version()
                && provider.selection.matches(version)
                && is_overlay_update(version, id.version())
                && let OverlayEligibility::Eligible =
                    check_overlay(self, &*source, &dep, &entry).await.ok()?
            {
                candidates.push(candidate);
            }
        }
        (!candidates.is_empty()).then_some((id, candidates))
    }
}
