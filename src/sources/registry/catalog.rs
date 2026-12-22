//! Experimental names-only discovery for a supplementary registry.

use std::path::Path;

use anyhow::Context as _;
use cargo_util::collections::HashSet;
use cargo_util::paths;
use futures::lock::Mutex;

use super::{LoadResponse, RegistrySource};
use crate::sources::source::Source;
use crate::util::{CargoResult, GlobalContext};
use crate::workspace::SourceId;

/// The overlay registry and its cached catalog.
pub(crate) struct Supplementary<'gctx> {
    pub source: RegistrySource<'gctx>,
    names: Mutex<Option<HashSet<String>>>,
}

impl<'gctx> Supplementary<'gctx> {
    pub fn new(id: SourceId, gctx: &'gctx GlobalContext) -> CargoResult<Self> {
        Ok(Self {
            source: RegistrySource::remote(id, gctx)?,
            names: Mutex::default(),
        })
    }

    /// Check catalog membership before querying the overlay index.
    pub async fn contains(&self, name: &str) -> CargoResult<bool> {
        let mut names = self.names.lock().await;
        if let Some(names) = &*names {
            return Ok(names.contains(name));
        }

        self.source.invalidate_cache();
        let index = &*self.source.ops;
        index.prepare()?;
        let root = index.assert_index_locked(index.index_path());
        let path = root.join(".cargo-catalog-cache");
        let cached = std::fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice::<(String, HashSet<String>)>(&data).ok());
        let version = cached.as_ref().map(|(v, _)| v.as_str());
        let loaded = match index.load(root, Path::new("catalog.json"), version).await? {
            LoadResponse::CacheValid => cached.context("missing cached catalog")?.1,
            LoadResponse::Data {
                raw_data,
                index_version,
            } => {
                let names: HashSet<String> = serde_json::from_slice(&raw_data)
                    .context("expected a JSON array of package names in catalog.json")?;
                let bytes = serde_json::to_vec(&(index_version.unwrap_or_default(), &names))?;
                paths::write_atomic(path, bytes)?;
                names
            }
            LoadResponse::NotFound => {
                anyhow::bail!("supplementary registry catalog.json unavailable")
            }
        };
        Ok(names.insert(loaded).contains(name))
    }
}
