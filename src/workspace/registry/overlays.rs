//! Resolve overlays and record their upstream registries in the lockfile.

use super::{InternedString, LockedMap, PackageRegistry};
use crate::resolver::Resolve;
use crate::util::{CanonicalUrl, CargoResult, VersionReqMatchMode, is_overlay};
use crate::workspace::{Dependency, PackageId, SourceId, Summary};
use cargo_util::collections::HashMap;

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

impl PackageRegistry<'_> {
    /// Register overlays for dependencies that stay locked.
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
    pub(super) fn redirect_locked_overlay(
        &self,
        dep: &Dependency,
    ) -> CargoResult<Option<Dependency>> {
        if self.locked_overlays.is_empty() || !dep.is_locked() {
            return Ok(None);
        }
        let Some((id, primary)) = find_locked_overlay_for(&self.locked_overlays, dep) else {
            return Ok(None);
        };
        anyhow::ensure!(
            is_overlay(id.version())
                && self.source_config.overlay_provider(primary) == Some(id.source_id()),
            "locked overlay `{id}` requires `-Zoverlay-registry` and a matching `overlay-with` for `{primary}`"
        );
        // Redirect only the query so the dependency retains its declared source for `overlay-of`.
        Ok(Some(dep.clone().map_source(primary, id.source_id())))
    }

    /// Whether a locked overlay satisfies `dep`.
    pub(crate) fn has_locked_overlay_for(&self, dep: &Dependency) -> bool {
        !self.locked_overlays.is_empty()
            && find_locked_overlay_for(&self.locked_overlays, dep).is_some()
    }
}
