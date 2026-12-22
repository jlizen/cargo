//! Supplementary selection and lockfile provenance for the registry experiment.

use super::PackageRegistry;
use crate::resolver::Resolve;
use crate::sources::IndexSummary;
use crate::sources::registry::catalog::Supplementary;
use crate::sources::source::{QueryKind, Source};
use crate::util::interning::InternedString;
use crate::util::{CargoResult, OnceExt, VersionReqMatchMode};
use crate::workspace::{Dependency, PackageId, SourceId};

impl<'gctx> PackageRegistry<'gctx> {
    /// Check that the consumer still authorizes each locked overlay being reused.
    pub(crate) fn authorize_supplements(
        &mut self,
        previous: Option<&Resolve>,
        keep: &dyn Fn(&PackageId) -> bool,
    ) -> CargoResult<()> {
        self.locked_supplements.clear();
        let Some(previous) = previous else {
            return Ok(());
        };
        for (id, key) in Self::marked(previous).filter(|(id, _)| keep(id)) {
            let primary = SourceId::from_url(&previous.metadata()[&key])?;
            anyhow::ensure!(
                !id.version().build.is_empty()
                    && self.source_config.supplementary(primary) == Some(id.source_id()),
                "locked supplementary release `{id}` requires its configured provider for `{primary}`"
            );
            self.locked_supplements.insert(id, primary);
        }
        Ok(())
    }

    fn marked(resolve: &Resolve) -> impl Iterator<Item = (PackageId, String)> + '_ {
        let metadata = resolve.metadata();
        let present = metadata
            .keys()
            .any(|k| k.starts_with("cargo-supplementary-v1 "));
        present
            .then_some(resolve)
            .into_iter()
            .flat_map(Resolve::iter)
            .filter(|id| id.source_id().is_remote_registry())
            .filter_map(|id| {
                let key = format!("cargo-supplementary-v1 {}", id.to_spec());
                metadata.contains_key(&key).then_some((id, key))
            })
    }

    /// Record the registry pairing for selected overlays in the lockfile.
    pub(crate) fn record_supplements(&self, resolved: &mut Resolve, previous: Option<&Resolve>) {
        for (_, key) in previous.into_iter().flat_map(Self::marked) {
            resolved.metadata_mut().remove(&key);
        }
        if self.supplements.is_empty() {
            return;
        }
        let mut selected = Vec::new();
        for parent in resolved.iter() {
            for (id, deps) in resolved.deps_not_replaced(parent) {
                if !self.supplements.contains_key(&id.source_id()) {
                    continue;
                }
                let primary = self.locked_supplements.get(&id).copied().or_else(|| {
                    deps.iter().map(Dependency::source_id).find(|p| {
                        self.source_config.supplementary(*p) == Some(id.source_id())
                            && !self
                                .patches_available
                                .get(p.canonical_url())
                                .is_some_and(|ids| ids.contains(&id))
                    })
                });
                if let Some(primary) = primary {
                    selected.push((
                        format!("cargo-supplementary-v1 {}", id.to_spec()),
                        primary.as_url().to_string(),
                    ));
                }
            }
        }
        resolved.metadata_mut().extend(selected);
    }

    fn supplementary(&self, id: SourceId) -> CargoResult<&Supplementary<'gctx>> {
        self.supplements[&id].try_borrow_with(|| Supplementary::new(id, self.gctx))
    }

    /// Load a specific revision independently of the current catalog.
    pub(super) async fn archived(
        &self,
        id: SourceId,
        name: InternedString,
        version: &semver::Version,
    ) -> CargoResult<IndexSummary> {
        let summary = self.supplementary(id)?.release(name, version).await?;
        anyhow::ensure!(
            summary
                .dependencies()
                .iter()
                .all(|d| self.source_config.supplementary(d.source_id()) == Some(id)),
            "archived dependencies must name the primary registry"
        );
        Ok(IndexSummary::Candidate(self.lock(summary)))
    }

    /// Select the requested or advertised revision of each eligible release.
    pub(super) async fn revisions(
        &self,
        id: SourceId,
        dep: &Dependency,
        primary: &dyn Source,
        f: &mut dyn FnMut(IndexSummary),
    ) -> CargoResult<()> {
        let name = dep.package_name();
        let precise = self.source_ids.borrow().get(&id).and_then(|(loaded, _)| {
            loaded
                .precise_registry_version(&name)
                .filter(|(from, _)| {
                    dep.version_req()
                        .matches(from, VersionReqMatchMode::Default)
                })
                .map(|(_, to)| to.clone())
        });
        let registry = self.supplementary(id)?;
        for entry in primary.query_vec(dep, QueryKind::Exact).await? {
            let base = entry.package_id();
            let version = base.version();
            if !matches!(entry, IndexSummary::Candidate(_)) {
                f(entry.map_summary(|s| self.lock(s)));
                continue;
            }
            let revision = if let Some(to) = &precise {
                if !version.cmp_precedence(to).is_eq() {
                    continue;
                }
                (to != version && !to.build.is_empty()).then(|| to.clone())
            } else {
                registry.preferred(base).await?
            };
            if let Some(revision) = revision {
                anyhow::ensure!(
                    !revision.build.is_empty()
                        && revision != *version
                        && revision.cmp_precedence(version).is_eq(),
                    "invalid supplementary revision {revision} for {base}"
                );
                f(self.archived(id, name, &revision).await?);
            } else {
                f(entry.map_summary(|s| self.lock(s)));
            }
        }
        Ok(())
    }
}
