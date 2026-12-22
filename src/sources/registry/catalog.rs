//! Experimental discovery and immutable metadata outside the registry index.

use std::path::Path;

use anyhow::{Context as _, ensure};
use cargo_util::collections::HashMap;
use cargo_util::paths;
use futures::lock::Mutex;
use semver::Version;

use super::{IndexSummary, LoadResponse, RegistrySource};
use crate::sources::source::Source;
use crate::util::interning::InternedString;
use crate::util::{CargoResult, GlobalContext};
use crate::workspace::{PackageId, SourceId};

type Catalog = HashMap<String, HashMap<Version, Version>>;

/// The overlay registry and its cached catalog.
pub(crate) struct Supplementary<'gctx> {
    pub source: RegistrySource<'gctx>,
    catalog: Mutex<Option<Catalog>>,
}

impl<'gctx> Supplementary<'gctx> {
    pub fn new(id: SourceId, gctx: &'gctx GlobalContext) -> CargoResult<Self> {
        Ok(Self {
            source: RegistrySource::remote(id, gctx)?,
            catalog: Mutex::default(),
        })
    }

    /// Look up the revision currently advertised for an upstream release.
    pub async fn preferred(&self, base: PackageId) -> CargoResult<Option<Version>> {
        let mut catalog = self.catalog.lock().await;
        if catalog.is_none() {
            self.source.invalidate_cache();
            let index = &*self.source.ops;
            index.prepare()?;
            let root = index.assert_index_locked(index.index_path());
            let path = root.join(".cargo-build-catalog");
            let cached = std::fs::read(&path)
                .ok()
                .and_then(|data| serde_json::from_slice::<(String, Catalog)>(&data).ok());
            let version = cached.as_ref().map(|(v, _)| v.as_str());
            *catalog = Some(
                match index.load(root, Path::new("catalog.json"), version).await? {
                    LoadResponse::CacheValid => cached.context("missing cached catalog")?.1,
                    LoadResponse::Data {
                        raw_data,
                        index_version,
                    } => {
                        let map: Catalog = serde_json::from_slice(&raw_data)?;
                        paths::write_atomic(
                            path,
                            serde_json::to_vec(&(index_version.unwrap_or_default(), &map))?,
                        )?;
                        map
                    }
                    LoadResponse::NotFound => anyhow::bail!("supplementary catalog unavailable"),
                },
            );
        }
        Ok(catalog
            .as_ref()
            .unwrap()
            .get(base.name().as_str())
            .and_then(|versions| versions.get(base.version()))
            .cloned())
    }

    /// Fetch immutable release metadata by full version, including build metadata.
    pub async fn release(
        &self,
        name: InternedString,
        version: &Version,
    ) -> CargoResult<IndexSummary> {
        let id = PackageId::new(name, version.clone(), self.source.source_id());
        let index = &*self.source.ops;
        index.prepare()?;
        let root = index.assert_index_locked(index.index_path());
        let relative = format!("releases/{name}/{version}.json");
        let cache = root
            .join(".cargo-releases")
            .join(name.as_str())
            .join(format!("{version}.json"));
        let data = match std::fs::read(&cache) {
            Ok(bytes) => bytes,
            Err(_) => {
                let LoadResponse::Data { raw_data, .. } =
                    index.load(root, Path::new(&relative), None).await?
                else {
                    anyhow::bail!("missing immutable release metadata for {id}")
                };
                raw_data
            }
        };
        let entry = IndexSummary::parse(&data, id.source_id(), self.source.gctx.cli_unstable())?;
        ensure!(
            entry.package_id() == id,
            "unexpected identity in {relative}"
        );
        let IndexSummary::Candidate(summary) = &entry else {
            anyhow::bail!("unusable archived release {id}");
        };
        if !cache.exists() {
            std::fs::create_dir_all(cache.parent().unwrap())?;
            paths::write_atomic(cache, data)?;
        }
        self.source.index.archived.borrow_mut().insert(
            id,
            summary.checksum().context("missing checksum")?.to_owned(),
        );
        Ok(entry)
    }
}
