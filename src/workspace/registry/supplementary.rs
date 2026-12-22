//! Supplementary prereleases retain the primary identity during resolution.

use super::PackageRegistry;
use crate::resolver::Resolve;
use crate::sources::IndexSummary;
use crate::sources::registry::catalog::Supplementary;
use crate::sources::source::{QueryKind, Source};
use crate::util::{CargoResult, OnceExt, OptVersionReq, VersionReqMatchMode};
use crate::workspace::{Dependency, PackageId, SourceId};
use cargo_util::collections::HashSet;

const PREFIX: &str = "cargo-overlay-v1 ";

impl<'gctx> PackageRegistry<'gctx> {
    /// Check that the consumer still authorizes each locked overlay being reused.
    pub(crate) fn authorize_supplements(
        &mut self,
        previous: Option<&Resolve>,
        keep: &dyn Fn(&PackageId) -> bool,
    ) -> CargoResult<()> {
        self.supplied.get_mut().clear();
        let Some(previous) = previous else {
            return Ok(());
        };
        let metadata = previous.metadata();
        if !metadata.keys().any(|key| key.starts_with(PREFIX)) {
            return Ok(());
        }
        for id in previous
            .iter()
            .filter(|id| id.source_id().is_remote_registry() && keep(id))
        {
            if let Some(value) = metadata.get(&format!("{PREFIX}{}", id.to_spec())) {
                let provider = SourceId::from_url(value)?;
                anyhow::ensure!(
                    !id.version().pre.is_empty()
                        && self.source_config.supplementary(id.source_id()) == Some(provider),
                    "locked supplementary release `{id}` requires its configured provider `{provider}`"
                );
                self.supplied.get_mut().insert(id);
            }
        }
        Ok(())
    }

    /// Record the registry pairing for selected overlays in the lockfile.
    pub(crate) fn record_supplements(&mut self, resolved: &mut Resolve) {
        resolved
            .metadata_mut()
            .retain(|key, _| !key.starts_with(PREFIX));
        let supplied = self.supplied.get_mut();
        supplied.retain(|id| resolved.contains(id));
        for id in supplied.iter() {
            let provider = self.source_config.supplementary(id.source_id()).unwrap();
            resolved.metadata_mut().insert(
                format!("{PREFIX}{}", id.to_spec()),
                provider.as_url().to_string(),
            );
        }
    }

    /// Query both registries while keeping the primary package identity.
    pub(super) async fn query_supplementary(
        &self,
        id: SourceId,
        dep: &Dependency,
        primary: &dyn Source,
        f: &mut dyn FnMut(IndexSummary),
    ) -> CargoResult<()> {
        let provider = || {
            self.supplement
                .try_borrow_with(|| Supplementary::new(id, self.gctx))
        };
        let source = dep.source_id();
        let mut emit = |s: IndexSummary| f(s.map_summary(|s| self.lock(s)));
        if let Some(v) = dep.version_req().locked_version() {
            let pkg = PackageId::new(dep.package_name(), v.clone(), source);
            if !self.supplied.borrow().contains(&pkg) {
                return primary.query(dep, QueryKind::Exact, &mut emit).await;
            }
            let query = dep.clone().map_source(source, id);
            let entries = provider()?
                .source
                .query_vec(&query, QueryKind::Exact)
                .await?;
            for entry in entries {
                if let IndexSummary::Candidate(s) | IndexSummary::Yanked(s) = &entry
                    && s.dependencies().iter().all(|d| d.source_id() == source)
                {
                    emit(entry.map_summary(|s| s.override_id(pkg)));
                    return Ok(());
                }
            }
            anyhow::bail!("missing locked supplementary release `{pkg}`");
        }

        let mut next = HashSet::default();
        primary
            .query(dep, QueryKind::Exact, &mut |entry| {
                if let IndexSummary::Candidate(s) = &entry {
                    let v = s.version();
                    if v.pre.is_empty()
                        && let Some(patch) = v.patch.checked_add(1)
                    {
                        next.insert((v.major, v.minor, patch));
                    }
                }
                emit(entry);
            })
            .await?;
        if next.is_empty() {
            return Ok(());
        }
        let registry = provider()?;
        let name = dep.package_name();
        if !registry.contains(&name).await? {
            return Ok(());
        }
        let query = Dependency::new_override(name, id);
        for entry in registry.source.query_vec(&query, QueryKind::Exact).await? {
            let IndexSummary::Candidate(s) = entry else {
                continue;
            };
            let v = s.version();
            if v.pre.is_empty()
                || !next.contains(&(v.major, v.minor, v.patch))
                || !dep.matches_ignoring_source(s.package_id(), VersionReqMatchMode::Prerelease)
                || s.dependencies().iter().any(|d| d.source_id() != source)
            {
                continue;
            }
            let mut exact = dep.clone();
            exact.set_version_req(OptVersionReq::exact(v));
            if primary
                .query_vec(&exact, QueryKind::RejectedVersions)
                .await?
                .is_empty()
            {
                let pkg = s.package_id().with_source_id(source);
                self.supplied.borrow_mut().insert(pkg);
                emit(IndexSummary::Candidate(s.override_id(pkg)));
            }
        }
        Ok(())
    }
}
