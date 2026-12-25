//! Implementation of configuration for various sources.
//!
//! This module will parse the various `source.*` TOML configuration keys into a
//! structure usable by Cargo itself. Currently, this is primarily used to map
//! sources to one another via the `replace-with` key in `.cargo/config`.

use std::cell::Cell;

use anyhow::{Context as _, bail};
use cargo_util::collections::HashMap;
use tracing::debug;
use url::Url;

use crate::context::{self, OptValue, OverlayMode, SourceConfigDef};
use crate::sources::overlay::DependencyConfusionThreatOverlaySource;
use crate::sources::registry::RegistryConfig;
use crate::sources::source::{OverlaySelection, Source};
use crate::sources::{CRATES_IO_REGISTRY, ReplacedSource};
use crate::util::errors::CargoResult;
use crate::util::{GlobalContext, IntoUrl};
use crate::workspace::GitReference;
use crate::workspace::{SourceId, SourceKind};

/// An `overlay-with` registry supplies downstream releases for crates from another registry.
#[derive(Clone, Copy)]
pub(crate) struct OverlayRegistry {
    /// The `source` recorded in `Cargo.lock` for these releases.
    pub(crate) id: SourceId,
    /// Whether Cargo can adopt new overlays automatically.
    pub(crate) mode: OverlayMode,
    /// Which overlays qualify, optionally narrowed by a local tag.
    pub(crate) selection: OverlaySelection,
}

/// Represents the entire [`[source]` replacement table][1] in Cargo configuration.
///
/// [1]: https://doc.rust-lang.org/nightly/cargo/reference/config.html#source
#[derive(Clone)]
pub struct SourceConfigMap<'gctx> {
    /// Mapping of source name to the toml configuration.
    cfgs: HashMap<String, SourceConfig>,
    /// Mapping of [`SourceId`] to the source name.
    id2name: HashMap<SourceId, String>,
    /// Mapping of sources to local registries that will be overlaid on them.
    local_overlays: HashMap<SourceId, SourceId>,
    /// The primary source name and registry selected by `overlay-with`.
    configured_overlay: Option<(String, OverlayRegistry)>,
    /// The primary registry and its advertised overlay registry.
    advertised_overlay: Cell<Option<(SourceId, OverlayRegistry)>>,
    /// Packaging disables discovery even when the command opted in.
    allow_advertised_overlay: bool,
    gctx: &'gctx GlobalContext,
}

/// Configuration for a particular source, found in TOML looking like:
///
/// ```toml
/// [source.crates-io]
/// registry = 'https://github.com/rust-lang/crates.io-index'
/// replace-with = 'foo'    # optional
/// ```
#[derive(Clone)]
struct SourceConfig {
    /// `SourceId` this source corresponds to, inferred from the various
    /// defined keys in the configuration.
    id: SourceId,

    /// Whether or not this source is replaced with another.
    ///
    /// This field is a tuple of `(name, location)` where `location` is where
    /// this configuration key was defined (such as the `.cargo/config` path
    /// or the environment variable name).
    replace_with: Option<(String, String)>,
    /// The overlay mode set in `[source]`, overriding `[registries]`.
    overlay: Option<OverlayMode>,
    /// The overlay tag set in `[source]`, overriding `[registries]`.
    overlay_tag: Option<String>,
}

fn effective_overlay_mode(mode: Option<OverlayMode>, local_tag: Option<&str>) -> OverlayMode {
    match (mode, local_tag) {
        (Some(mode), _) => mode,
        (None, Some(_)) => OverlayMode::Auto,
        (None, None) => OverlayMode::Manual,
    }
}

/// Why Cargo is checking overlay eligibility.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayQuery {
    /// Consider new overlays automatically during dependency resolution.
    AutoSelect,
    /// Filter retained overlays and explicit `--overlay-only` updates, even in manual mode.
    UpdateLocked,
    /// Suggest releases that a manual update could apply with `--overlay-only`.
    Suggest,
}

/// How a source selects overlays before reading the registry's `config.json`.
#[derive(Clone, Copy, Default)]
pub(crate) struct OverlayPolicy {
    /// Selection derived from consumer configuration.
    pub(crate) selection: Option<OverlaySelection>,
    /// Whether to look up the registry's advertised overlay tag.
    pub(super) discover_registry_tag: bool,
    /// An advertised registry takes precedence over all overlays in this index.
    pub(super) discover_registry_provider: bool,
}

impl OverlayPolicy {
    /// Determine which overlays Cargo can select from this index.
    pub(super) fn resolve(
        self,
        config: Option<RegistryConfig>,
    ) -> CargoResult<Option<OverlaySelection>> {
        if self.discover_registry_provider
            && config.as_ref().is_some_and(|c| c.overlay_with.is_some())
        {
            return Ok(None);
        }
        if !self.discover_registry_tag {
            return Ok(self.selection);
        }
        match config.and_then(|c| c.overlay_tag) {
            Some(tag) => OverlaySelection::tag(&tag).map(Some),
            None => Ok(self.selection),
        }
    }
}

impl<'gctx> SourceConfigMap<'gctx> {
    /// Like [`SourceConfigMap::empty`] but includes sources from source
    /// replacement configurations.
    pub fn new(gctx: &'gctx GlobalContext) -> CargoResult<SourceConfigMap<'gctx>> {
        let mut base = SourceConfigMap::empty(gctx)?;
        let sources: Option<HashMap<String, SourceConfigDef>> = gctx.get(["source"])?;
        if let Some(sources) = sources {
            let mut overlay = None;
            for (key, mut value) in sources {
                if gctx.cli_unstable().overlay_registries_enabled()
                    && let Some(target) = value.overlay_with.take()
                {
                    anyhow::ensure!(overlay.is_none(), "only one overlay registry is supported");
                    overlay = Some((key.clone(), target));
                }
                base.add_config(key, value)?;
            }
            if let Some((primary, target)) = overlay {
                let provider = base.validate_overlay(&primary, &target)?;
                let registry =
                    base.overlay_registry(base.cfgs[&primary].id, provider, OverlayMode::Auto)?;
                base.configured_overlay = Some((primary, registry));
            }
        }

        Ok(base)
    }

    /// Like [`SourceConfigMap::new`] but includes sources from source
    /// replacement configurations.
    pub fn new_with_overlays(
        gctx: &'gctx GlobalContext,
        overlays: impl IntoIterator<Item = (SourceId, SourceId)>,
    ) -> CargoResult<SourceConfigMap<'gctx>> {
        let mut base = SourceConfigMap::new(gctx)?;
        base.local_overlays = overlays.into_iter().collect();
        Ok(base)
    }

    /// Creates the default set of sources that doesn't take `[source]`
    /// replacement into account.
    pub fn empty(gctx: &'gctx GlobalContext) -> CargoResult<SourceConfigMap<'gctx>> {
        let mut base = SourceConfigMap {
            cfgs: HashMap::default(),
            id2name: HashMap::default(),
            local_overlays: HashMap::default(),
            configured_overlay: None,
            advertised_overlay: Cell::new(None),
            allow_advertised_overlay: gctx.cli_unstable().advertised_overlay_registry,
            gctx,
        };
        base.add(
            CRATES_IO_REGISTRY,
            SourceConfig {
                id: SourceId::crates_io(gctx)?,
                replace_with: None,
                overlay: None,
                overlay_tag: None,
            },
        )?;
        if SourceId::crates_io_is_sparse(gctx)? {
            base.add(
                CRATES_IO_REGISTRY,
                SourceConfig {
                    id: SourceId::crates_io_maybe_sparse_http(gctx)?,
                    replace_with: None,
                    overlay: None,
                    overlay_tag: None,
                },
            )?;
        }
        if let Ok(url) = gctx.get_env("__CARGO_TEST_CRATES_IO_URL_DO_NOT_USE_THIS") {
            base.add(
                CRATES_IO_REGISTRY,
                SourceConfig {
                    id: SourceId::for_alt_registry(&url.parse()?, CRATES_IO_REGISTRY)?,
                    replace_with: None,
                    overlay: None,
                    overlay_tag: None,
                },
            )?;
        }
        Ok(base)
    }

    /// Returns the [`GlobalContext`] this source config map is associated with.
    pub fn gctx(&self) -> &'gctx GlobalContext {
        self.gctx
    }

    // crates.io has distinct Git and sparse source IDs.
    fn same_registry(a: SourceId, b: SourceId) -> bool {
        a == b || (a.is_crates_io() && b.is_crates_io())
    }

    /// Check that the primary and overlay registries use separate sources.
    fn validate_overlay(&self, primary: &str, target: &str) -> CargoResult<SourceId> {
        let source = self
            .cfgs
            .get(target)
            .with_context(|| format!("unknown overlay source `{target}` for `source.{primary}`"))?;
        let id = self.cfgs[primary].id;
        if !id.is_remote_registry()
            || !source.id.is_remote_registry()
            || Self::same_registry(id, source.id)
        {
            bail!("use a separate registry for `source.{primary}.overlay-with`");
        }
        let (_, upstream) = self.resolve_replacement(primary)?;
        let (_, provider) = self.resolve_replacement(target)?;
        anyhow::ensure!(
            !Self::same_registry(upstream, provider),
            "overlay registry and primary must use separate sources"
        );
        Self::check_overlay_index(source.id, provider)?;
        Ok(source.id)
    }

    /// Return the source ID for an advertised overlay registry.
    fn parse_advertised_overlay(url: &str) -> CargoResult<SourceId> {
        let url = Url::parse(url).context("invalid `overlay-with` index URL")?;
        // Allow sparse URLs here so `check_overlay_index` can report the Git requirement.
        anyhow::ensure!(
            matches!(
                url.scheme(),
                "https" | "http" | "sparse+https" | "sparse+http"
            ) && url.has_host(),
            "expected an HTTP(S) registry index for `overlay-with`"
        );
        anyhow::ensure!(
            url.password().is_none(),
            "registry URLs may not contain passwords"
        );
        SourceId::for_registry(&url)
    }

    /// Require an index Cargo can query locally to avoid a request per dependency.
    fn check_overlay_index(provider: SourceId, mirror: SourceId) -> CargoResult<()> {
        anyhow::ensure!(
            !provider.is_sparse()
                && matches!(
                    mirror.kind(),
                    SourceKind::Registry | SourceKind::LocalRegistry | SourceKind::Directory
                ),
            "`overlay-with` requires a Git registry index (mirrors may use a Git index, local-registry or directory)"
        );
        Ok(())
    }

    /// Return the overlay registry for this primary registry, if any.
    pub(crate) fn overlay_provider(&self, id: SourceId) -> Option<OverlayRegistry> {
        if let Some((name, provider)) = &self.configured_overlay {
            return (self.id2name.get(&id)? == name).then_some(*provider);
        }
        let (primary, provider) = self.advertised_overlay.get()?;
        (primary == id).then_some(provider)
    }

    /// Whether to consult this registry for an overlay advertisement.
    pub(crate) fn should_discover_overlay(&self, id: SourceId) -> bool {
        if !self.allow_advertised_overlay
            || self.configured_overlay.is_some()
            || !id.is_remote_registry()
        {
            return false;
        }
        if let Some((primary, provider)) = self.advertised_overlay.get() {
            // Don't follow advertisements from the overlay registry itself.
            if id == provider.id {
                return false;
            }
            if id == primary {
                // A locked lookup may have read a cached advertisement.
                // Recheck it in case the index has since been refreshed.
                return primary.has_locked_precise();
            }
        }
        true
    }

    /// Validate and record the overlay registry advertised in `config.json`.
    pub(crate) fn record_advertised_overlay(
        &self,
        source: &dyn Source,
        url: Option<String>,
    ) -> CargoResult<()> {
        let primary = source.source_id();
        let Some(url) = url else {
            anyhow::ensure!(
                self.overlay_provider(primary).is_none(),
                "{primary} stopped advertising its overlay provider during resolution"
            );
            return Ok(());
        };
        let provider = Self::parse_advertised_overlay(&url)?;
        let mirror = match self.id2name.get(&provider) {
            Some(name) => self.resolve_replacement(name)?.1,
            None => provider,
        };
        let upstream = source.replaced_source_id();
        anyhow::ensure!(
            !Self::same_registry(primary, provider) && !Self::same_registry(upstream, mirror),
            "expected a separate registry for `overlay-with`"
        );
        Self::check_overlay_index(provider, mirror)?;
        if let Some((previous, advertised)) = self.advertised_overlay.get() {
            anyhow::ensure!(
                previous == primary,
                "only one overlay registry is supported"
            );
            anyhow::ensure!(
                advertised.id == provider,
                "{primary} changed its overlay registry during resolution"
            );
        }
        let provider = self.overlay_registry(primary, provider, OverlayMode::Manual)?;
        // Keep the updated lock status even when the source IDs compare equal.
        self.advertised_overlay.set(Some((primary, provider)));
        Ok(())
    }

    /// Whether any primary registry has an overlay registry.
    pub(crate) fn has_overlay(&self) -> bool {
        self.configured_overlay.is_some() || self.advertised_overlay.get().is_some()
    }

    pub(crate) fn disable_overlay_registry(&mut self) {
        self.configured_overlay = None;
        self.advertised_overlay.set(None);
        self.allow_advertised_overlay = false;
    }

    /// Follow `replace-with` to the final source name and ID without loading it.
    fn resolve_replacement<'a>(&'a self, orig_name: &'a str) -> CargoResult<(&'a str, SourceId)> {
        let mut name = orig_name;
        let mut cfg_loc = "";
        loop {
            let Some(cfg) = self.cfgs.get(name) else {
                // Attempt to interpret the source name as an alt registry name
                if let Ok(alt_id) = SourceId::alt_registry(self.gctx, name) {
                    debug!("following pointer to registry {}", name);
                    return Ok((name, alt_id));
                }
                bail!(
                    "could not find a configured source with the \
                     name `{}` when attempting to lookup `{}` \
                     (configuration in `{}`)",
                    name,
                    orig_name,
                    cfg_loc
                );
            };
            match &cfg.replace_with {
                Some((s, c)) => {
                    name = s;
                    cfg_loc = c;
                }
                None => return Ok((name, cfg.id)),
            }
            debug!("following pointer to {}", name);
            if name == orig_name {
                bail!(
                    "detected a cycle of `replace-with` sources, the source \
                     `{}` is eventually replaced with itself \
                     (configuration in `{}`)",
                    name,
                    cfg_loc
                )
            }
        }
    }

    /// Gets the [`Source`] for a given [`SourceId`].
    pub fn load(&self, id: SourceId) -> CargoResult<Box<dyn Source + 'gctx>> {
        debug!("loading: {}", id);

        let Some(orig_name) = self.id2name.get(&id) else {
            return self.load_with_local_overlay(id, id);
        };
        let (name, new_id) = self.resolve_replacement(orig_name)?;
        if id == new_id && name == orig_name {
            return self.load_with_local_overlay(id, id);
        }
        let new_id = new_id.with_precise_from(id);
        let new_src = self.load_with_local_overlay(id, new_id)?;
        let old_src = id.load(self.gctx)?;
        if !new_src.supports_checksums() && old_src.supports_checksums() {
            bail!(
                "\
cannot replace `{orig}` with `{name}`, the source `{orig}` supports \
checksums, but `{name}` does not

a lock file compatible with `{orig}` cannot be generated in this situation
",
                orig = orig_name,
                name = name
            );
        }

        if old_src.requires_precise() && !id.has_precise() {
            bail!(
                "\
the source {orig} requires a lock file to be present first before it can be
used against vendored source code

remove the source replacement configuration, generate a lock file, and then
restore the source replacement configuration to continue the build
",
                orig = orig_name
            );
        }

        Ok(Box::new(ReplacedSource::new(id, new_id, new_src)))
    }

    /// Check overlay eligibility using the source that supplies the packages.
    pub(crate) async fn resolve_overlay_selection(
        &self,
        source: &dyn Source,
        query: OverlayQuery,
    ) -> CargoResult<Option<OverlaySelection>> {
        let policy = self.overlay_policy(source.replaced_source_id(), query)?;
        if policy.discover_registry_tag {
            return policy.resolve(source.registry_config().await?);
        }
        Ok(policy.selection)
    }

    fn overlay_settings(&self, id: SourceId) -> CargoResult<(Option<OverlayMode>, Option<String>)> {
        let unstable = self.gctx.cli_unstable();
        let registry = if id.is_crates_io() {
            self.gctx.get(["registries", CRATES_IO_REGISTRY])?
        } else if id.is_remote_registry() {
            self.gctx.registry_config(&id)?
        } else {
            None
        };
        let source = self.id2name.get(&id).and_then(|name| self.cfgs.get(name));
        let mode = source
            .and_then(|s| s.overlay)
            .or_else(|| registry.as_ref()?.overlay);
        let tag = source
            .and_then(|s| s.overlay_tag.clone())
            .or_else(|| registry?.overlay_tag)
            .filter(|_| unstable.overlay_tag || unstable.advertised_overlay_tag);

        Ok((mode, tag))
    }

    fn overlay_registry(
        &self,
        primary: SourceId,
        id: SourceId,
        default_mode: OverlayMode,
    ) -> CargoResult<OverlayRegistry> {
        let (mode, tag) = self.overlay_settings(primary)?;
        Ok(OverlayRegistry {
            id,
            mode: mode.unwrap_or(default_mode),
            selection: match tag {
                Some(tag) => OverlaySelection::tag(&tag)?,
                None => OverlaySelection::SharedPrefix,
            },
        })
    }

    fn overlay_policy(&self, id: SourceId, query: OverlayQuery) -> CargoResult<OverlayPolicy> {
        let unstable = self.gctx.cli_unstable();
        if !unstable.same_source_overlays() {
            return Ok(OverlayPolicy::default());
        }

        let (mode, tag) = self.overlay_settings(id)?;
        let mode = effective_overlay_mode(mode, tag.as_deref());

        match (mode, query) {
            // Manual mode requires an explicit update to adopt overlays.
            (OverlayMode::Manual, OverlayQuery::AutoSelect) => Ok(OverlayPolicy::default()),
            // Automatic resolution already considered available overlays.
            (OverlayMode::Auto, OverlayQuery::Suggest) => Ok(OverlayPolicy::default()),
            // Check for overlays, filtering by tag when one applies.
            (OverlayMode::Manual, OverlayQuery::UpdateLocked | OverlayQuery::Suggest)
            | (OverlayMode::Auto, OverlayQuery::AutoSelect | OverlayQuery::UpdateLocked) => {
                match tag {
                    // A local tag takes precedence over the registry's tag.
                    Some(tag) => Ok(OverlayPolicy {
                        selection: Some(OverlaySelection::tag(&tag)?),
                        ..OverlayPolicy::default()
                    }),
                    None => Ok(OverlayPolicy {
                        selection: unstable
                            .overlay_convention
                            .then_some(OverlaySelection::SharedPrefix),
                        discover_registry_tag: unstable.advertised_overlay_tag
                            && id.is_remote_registry(),
                        ..OverlayPolicy::default()
                    }),
                }
            }
        }
    }

    fn automatic_overlay_policy(
        &self,
        original: SourceId,
        id: SourceId,
    ) -> CargoResult<OverlayPolicy> {
        // An external registry supplies all automatic overlays for this source,
        // so ignore any downstream releases in the mirror.
        if self.overlay_provider(original).is_some() {
            return Ok(OverlayPolicy::default());
        }

        let mut policy = self.overlay_policy(id, OverlayQuery::AutoSelect)?;
        if policy.selection.is_some() || policy.discover_registry_tag {
            policy.discover_registry_provider = self.should_discover_overlay(original);
        }
        Ok(policy)
    }

    /// Gets the [`Source`] for a given [`SourceId`] without performing any source replacement.
    fn load_with_local_overlay(
        &self,
        original: SourceId,
        id: SourceId,
    ) -> CargoResult<Box<dyn Source + 'gctx>> {
        let policy = self.automatic_overlay_policy(original, id)?;
        let src = id.load_with_overlay_policy(self.gctx, policy)?;
        if let Some(overlay_id) = self.local_overlays.get(&id) {
            let overlay = overlay_id.load(self.gctx())?;
            Ok(Box::new(DependencyConfusionThreatOverlaySource::new(
                overlay, src,
            )))
        } else {
            Ok(src)
        }
    }

    /// Adds a source config with an associated name.
    fn add(&mut self, name: &str, cfg: SourceConfig) -> CargoResult<()> {
        if let Some(old_name) = self.id2name.insert(cfg.id, name.to_string()) {
            // The user is allowed to redefine the built-in crates-io
            // definition from `empty()`.
            if name != CRATES_IO_REGISTRY {
                bail!(
                    "source `{}` defines source {}, but that source is already defined by `{}`\n\
                     note: Sources are not allowed to be defined multiple times.",
                    name,
                    cfg.id,
                    old_name
                );
            }
        }
        self.cfgs.insert(name.to_string(), cfg);
        Ok(())
    }

    /// Adds a source config from TOML definition.
    fn add_config(&mut self, name: String, def: SourceConfigDef) -> CargoResult<()> {
        let mut srcs = Vec::new();
        if let Some(registry) = def.registry {
            let url = url(&registry, &format!("source.{}.registry", name))?;
            srcs.push(SourceId::for_source_replacement_registry(&url, &name)?);
        }
        if let Some(local_registry) = def.local_registry {
            let path = local_registry.resolve(self.gctx.cwd());
            srcs.push(SourceId::for_local_registry(&path)?);
        }
        if let Some(directory) = def.directory {
            let path = directory.resolve(self.gctx.cwd());
            srcs.push(SourceId::for_directory(&path)?);
        }
        if let Some(git) = def.git {
            let url = url(&git, &format!("source.{}.git", name))?;
            let reference = match def.branch {
                Some(b) => GitReference::Branch(b.val),
                None => match def.tag {
                    Some(b) => GitReference::Tag(b.val),
                    None => match def.rev {
                        Some(b) => GitReference::Rev(b.val),
                        None => GitReference::DefaultBranch,
                    },
                },
            };
            srcs.push(SourceId::for_git(&url, reference)?);
        } else {
            let check_not_set = |key, v: OptValue<String>| {
                if let Some(val) = v {
                    bail!(
                        "source definition `source.{}` specifies `{}`, \
                         but that requires a `git` key to be specified (in {})",
                        name,
                        key,
                        val.definition
                    );
                }
                Ok(())
            };
            check_not_set("branch", def.branch)?;
            check_not_set("tag", def.tag)?;
            check_not_set("rev", def.rev)?;
        }
        if name == CRATES_IO_REGISTRY && srcs.is_empty() {
            srcs.push(SourceId::crates_io_maybe_sparse_http(self.gctx)?);
        }

        match srcs.len() {
            0 => bail!(
                "no source location specified for `source.{}`, need \
                 `registry`, `local-registry`, `directory`, or `git` defined",
                name
            ),
            1 => {}
            _ => bail!(
                "more than one source location specified for `source.{}`",
                name
            ),
        }
        let src = srcs[0];

        let replace_with = def
            .replace_with
            .map(|val| (val.val, val.definition.to_string()));

        self.add(
            &name,
            SourceConfig {
                id: src,
                replace_with,
                overlay: def.overlay,
                overlay_tag: def.overlay_tag,
            },
        )?;

        return Ok(());

        fn url(val: &context::Value<String>, key: &str) -> CargoResult<Url> {
            let url = val.val.into_url().with_context(|| {
                format!(
                    "configuration key `{}` specified an invalid \
                     URL (in {})",
                    key, val.definition
                )
            })?;

            Ok(url)
        }
    }
}

#[test]
fn unchanged_advertisement_stops_discovery_after_refresh() -> CargoResult<()> {
    let gctx = GlobalContext::default()?;
    let mut config = SourceConfigMap::empty(&gctx)?;
    config.allow_advertised_overlay = true;
    let primary = SourceId::for_registry(&Url::parse("https://primary.invalid/index")?)?;
    let url = "https://security.invalid/index";

    let locked = primary.with_locked_precise().load(&gctx)?;
    config.record_advertised_overlay(&*locked, Some(url.into()))?;
    assert!(config.should_discover_overlay(primary));

    let refreshed = primary.load(&gctx)?;
    config.record_advertised_overlay(&*refreshed, Some(url.into()))?;
    assert!(!config.should_discover_overlay(primary));
    Ok(())
}
