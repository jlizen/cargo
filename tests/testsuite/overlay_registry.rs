//! Resolve overlays from a separate registry and preserve provider identity.

use cargo_test_support::registry::{self, Package};
use cargo_test_support::{Execs, Project, project, str};

use crate::prelude::*;

fn setup() -> Project {
    let security = registry::alt_init();
    project()
        .file(
            "Cargo.toml",
            r#"
            [package]
            name = "consumer"
            edition = "2021"

            [dependencies]
            foo = "1.2.3"
        "#,
        )
        .file("src/lib.rs", "")
        .file(
            ".cargo/config.toml",
            &format!(
                r#"
            [source.crates-io]
            overlay-with = "security"

            [source.security]
            registry = "{}"
        "#,
                security.index_url()
            ),
        )
        .build()
}

#[track_caller]
fn assert_upstream(p: &Project, version: &str, checksum: &str) {
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "foo"
version = "{version}"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{checksum}"
"#
        ),
    );
}

#[track_caller]
fn assert_overlay(p: &Project, version: &str, checksum: &str) {
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
version = 4
...
name = "foo"
version = "{version}"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{checksum}"
"#
        ),
    );
}

fn check_provider_mirror(p: &Project, mirror: &str, checksum: Option<&str>) {
    let provider = p.root().join("absent").to_url();
    p.change_file(
        ".cargo/config.toml",
        &format!(
            r#"
            [source.crates-io]
            overlay-with = "security"
            [source.security]
            registry = "{provider}"
            replace-with = "mirror"
            [source.mirror]
            {mirror}
            "#
        ),
    );
    Package::new("foo", "1.2.3").publish();
    run(p, "generate-lockfile");
    let lock = p.read_lockfile();
    let checksum = checksum
        .map(|sum| format!("checksum = \"{sum}\"\n"))
        .unwrap_or_default();
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "foo"
version = "1.2.4-0.fix.1"
source = "registry+[ROOTURL]/foo/absent"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
{checksum}"#
        ),
    );
    run(p, "check --locked");
    assert_eq!(lock, p.read_lockfile());
}

#[cargo_test]
fn remote_mirror_preserves_provider_identity() {
    let p = setup();
    let checksum = Package::new("foo", "1.2.4-0.fix.1")
        .alternative(true)
        .publish();
    let mirror = format!("registry = '{}'", registry::alt_registry_path().to_url());
    check_provider_mirror(&p, &mirror, Some(&checksum));
}

#[cargo_test]
fn local_registry_mirror_preserves_provider_identity() {
    let p = setup();
    let checksum = Package::new("foo", "1.2.4-0.fix.1")
        .alternative(true)
        .local(true)
        .publish();
    let mirror = format!(
        "local-registry = '{}'",
        registry::alt_registry_path().display()
    );
    check_provider_mirror(&p, &mirror, Some(&checksum));
}

#[cargo_test]
fn directory_mirror_preserves_provider_identity() {
    let p = setup();
    p.change_file(
        "vendor/foo/Cargo.toml",
        "[package]\nname = 'foo'\nversion = '1.2.4-0.fix.1'\nedition = '2021'",
    );
    p.change_file("vendor/foo/src/lib.rs", "");
    p.change_file(
        "vendor/foo/.cargo-checksum.json",
        r#"{"files":{},"package":null}"#,
    );
    check_provider_mirror(&p, "directory = 'vendor'", None);
}

#[cargo_test]
fn sparse_overlay_index_is_rejected() {
    let p = setup();
    for config in [
        "source.security.registry='sparse+https://security.invalid/'",
        "source.security.replace-with='sparse-mirror'",
    ] {
        p.cargo("check -Zoverlay-registry")
            .masquerade_as_nightly_cargo(&["overlay-registry"])
            .arg("--config")
            .arg("source.sparse-mirror.registry='sparse+https://mirror.invalid/'")
            .arg("--config")
            .arg(config)
            .with_status(101)
            .with_stderr_data(str![[r#"
...
[..]`overlay-with` requires a Git registry index (mirrors may use a Git index, local-registry or directory)
...
"#]])
            .run();
    }
}

#[cargo_test]
fn primary_and_provider_cannot_share_a_mirror() {
    let p = setup();
    p.cargo("check -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .arg("--config")
        .arg("source.security.replace-with='dummy-registry'")
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]overlay registry and primary must use separate sources
...
"#]])
        .run();
}

#[cargo_test]
fn overlay_with_is_ignored_without_the_flag() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.fix.1")
        .alternative(true)
        .publish();
    p.cargo("tree")
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
}

fn run(p: &Project, command: &str) {
    p.cargo(&format!("{command} -Zoverlay-registry"))
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .run();
}

#[cargo_test]
fn packaged_lockfile_excludes_external_overlays() {
    let p = setup();
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml")
            .replace("[package]", "[package]\nversion = '1.0.0'")
            + "\nbar = '1'\n"),
    );
    let bar = Package::new("bar", "1.0.0").publish();
    let upstream = Package::new("foo", "1.2.3").publish();
    let overlay = Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();

    let check_archive = || {
        let name = "consumer-1.0.0.crate";
        let archive = std::fs::File::open(p.root().join("target/package").join(name)).unwrap();
        cargo_test_support::publish::validate_crate_contents(
            archive,
            name,
            &["Cargo.lock", "Cargo.toml", "Cargo.toml.orig", "src/lib.rs"],
            [(
                "Cargo.lock",
                format!(
                    r#"...
name = "bar"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{bar}"
...
name = "foo"
version = "1.2.3"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{upstream}"
"#
                ),
            )],
        );
    };
    run(&p, "package");
    check_archive();

    run(&p, "generate-lockfile");
    assert_overlay(&p, "1.2.4-0.acme.1", &overlay);
    let lock = p.read_lockfile();
    Package::new("bar", "1.1.0").publish();
    run(&p, "publish --dry-run --registry dummy-registry");
    check_archive();
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn package_rejects_a_pin_only_available_in_the_overlay_registry() {
    let p = setup();
    let version = "1.2.4-0.acme.1";
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml")
            .replace("[package]", "[package]\nversion = '1.0.0'")
            .replace("1.2.3", &format!("={version}")),
    );
    Package::new("foo", "1.2.3").publish();
    let checksum = Package::new("foo", version).alternative(true).publish();
    run(&p, "generate-lockfile");
    assert_overlay(&p, version, &checksum);
    let lock = p.read_lockfile();

    p.cargo("package -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[ERROR] failed to prepare local package for uploading

Caused by:
  failed to select a version for the requirement `foo = "=1.2.4-0.acme.1"`
  candidate versions found which didn't match: 1.2.3
  location searched: `dummy-registry` index (which is replacing registry `crates-io`)
  required by package `consumer v1.0.0 ([ROOT]/foo)`
...
"#]])
        .run();
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn latest_overlay_locks_provider_and_checksum() {
    let p = setup();
    // The prefix alone does not opt the primary registry into prereleases.
    Package::new("foo", "1.2.4-0.primary.1").publish();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.fix.1")
        .alternative(true)
        .publish();
    let checksum = Package::new("foo", "1.2.4-0.fix.2")
        .alternative(true)
        .publish();
    p.cargo("check -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data(str![[r#"
...
[ADDING] foo v1.2.4-0.fix.2 (registry `security`) (downstream release)
...
"#]])
        .run();
    let lock = p.read_lockfile();
    assert_overlay(&p, "1.2.4-0.fix.2", &checksum);
    let upstream = Package::new("foo", "1.2.4").publish();
    run(&p, "check --locked");
    assert_eq!(p.read_lockfile(), lock);
    run(&p, "update");
    assert_upstream(&p, "1.2.4", &upstream);
}

#[cargo_test]
fn update_without_overlay_flag_returns_to_upstream() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    let checksum = Package::new("foo", "1.2.4-0.mypatch.1")
        .alternative(true)
        .publish();
    p.cargo("generate-lockfile").run();
    let upstream = p.read_lockfile();

    for command in ["update", "update -p foo"] {
        run(&p, "update");
        assert_overlay(&p, "1.2.4-0.mypatch.1", &checksum);
        p.cargo(command).run();
        assert_eq!(p.read_lockfile(), upstream);
    }
}

fn manual() -> Project {
    let p = setup();
    let config = p.read_file(".cargo/config.toml");
    p.change_file(
        ".cargo/config.toml",
        &config.replace(
            "[source.crates-io]",
            "[source.crates-io]\noverlay = 'manual'",
        ),
    );
    p
}

#[cargo_test]
fn manual_mode_skips_new_overlays() {
    let p = manual();
    let base = Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    Package::new("foo", "1.2.4-0.acme.2")
        .alternative(true)
        .yanked(true)
        .publish();
    let collision = "1.2.4-0.acme.3";
    Package::new("foo", collision).publish();
    Package::new("foo", collision).alternative(true).publish();
    p.cargo("generate-lockfile -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[UPDATING] `security` index
[NOTE] downstream release v1.2.4-0.acme.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zoverlay-registry` to apply downstream releases

"#]])
        .run();
    assert_upstream(&p, "1.2.3", &base);
    p.cargo("tree --locked -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data(str![[r#"
[DOWNLOADING] crates ...
[DOWNLOADED] foo v1.2.3 (registry `dummy-registry`)

"#]])
        .run();
    p.cargo("tree --frozen -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data("")
        .run();
    p.cargo("update -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 0 packages to highest compatible versions
[UPDATING] `security` index
[NOTE] downstream release v1.2.4-0.acme.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zoverlay-registry` to apply downstream releases

"#]])
        .run();
    assert_upstream(&p, "1.2.3", &base);
}

#[cargo_test]
fn one_update_hint_for_multiple_downstream_releases() {
    let p = manual();
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "\nbar = '1'\n"));
    for name in ["foo", "bar"] {
        Package::new(name, "1.2.3").publish();
        Package::new(name, "1.2.4-0.acme.1")
            .alternative(true)
            .publish();
    }
    p.cargo("generate-lockfile -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 2 packages to highest compatible versions
[UPDATING] `security` index
[NOTE] downstream release v1.2.4-0.acme.1 available for bar v1.2.3
[NOTE] downstream release v1.2.4-0.acme.1 available for foo v1.2.3
[HELP] run `cargo update --overlay-only -Zoverlay-registry` to apply downstream releases

"#]])
        .run();
}

#[cargo_test]
fn update_hint_distinguishes_identical_versions_from_both_registries() {
    let p = manual();
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml")
            + "\nfoo2 = { package = 'foo', version = '1', registry = 'alternative' }\n"),
    );
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.3").alternative(true).publish();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    p.cargo("generate-lockfile -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data(str![[r#"
...
[NOTE] downstream release v1.2.4-0.acme.1 available for foo v1.2.3
[HELP] run `cargo update -p registry+https://github.com/rust-lang/crates.io-index#foo@1.2.3 --overlay-only -Zoverlay-registry` to apply downstream releases

"#]])
        .run();
}

#[cargo_test]
fn missing_overlay_index_does_not_block_a_manual_build() {
    let p = manual();
    let base = Package::new("foo", "1.2.3").publish();
    let missing = p.root().join("missing").to_url();
    let config = p.read_file(".cargo/config.toml");
    p.change_file(
        ".cargo/config.toml",
        &config.replace(
            registry::alt_registry_path().to_url().as_str(),
            missing.as_str(),
        ),
    );
    run(&p, "check");
    assert_upstream(&p, "1.2.3", &base);
}

#[cargo_test]
fn targeted_and_graph_wide_updates_in_manual_mode() {
    let p = manual();
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml") + "\nbar = { version = '1', registry = 'alternative' }\n"),
    );
    Package::new("foo", "1.2.3").publish();
    Package::new("bar", "1.0.0").alternative(true).publish();
    run(&p, "generate-lockfile");

    let first = Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    Package::new("foo", "1.2.4").publish();
    Package::new("foo", "1.2.5-0.acme.1")
        .alternative(true)
        .publish();
    Package::new("bar", "1.1.0").alternative(true).publish();
    run(&p, "update -p foo --overlay-only");
    assert_overlay(&p, "1.2.4-0.acme.1", &first);

    let second = Package::new("foo", "1.2.4-0.acme.2")
        .alternative(true)
        .publish();
    run(&p, "update --overlay-only");
    assert_overlay(&p, "1.2.4-0.acme.2", &second);
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "bar"
version = "1.0.0"
...
"#]],
    );
}

#[cargo_test]
fn overlay_only_requires_opt_in_and_a_lockfile() {
    let p = setup();
    p.cargo("update --overlay-only")
        .with_status(101)
        .with_stderr_data(str![[r#"
[ERROR] `--overlay-only` requires an unstable overlay flag

"#]])
        .run();
    p.cargo("update --overlay-only -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_status(101)
        .with_stderr_data(str![[r#"
[ERROR] applying overlays requires a Cargo.lock file

"#]])
        .run();
}

#[cargo_test]
fn recursive_overlay_only_update() {
    let p = setup();
    Package::new("foo", "1.2.3")
        .dep("bar", "1")
        .dep("baz", "1")
        .publish();
    Package::new("bar", "1.0.0").dep("leaf", "1").publish();
    Package::new("leaf", "1.0.0").publish();
    Package::new("baz", "1.0.0").publish();
    run(&p, "generate-lockfile");

    let overlay = "1.0.1-0.acme.1";
    Package::new("bar", overlay)
        .alternative(true)
        .dep("leaf", "1")
        .publish();
    for name in ["leaf", "baz"] {
        Package::new(name, overlay).alternative(true).publish();
    }
    // Both registries added this version since the lockfile was written.
    let collision = "1.0.1-0.acme.2";
    Package::new("bar", collision).publish();
    Package::new("bar", collision).alternative(true).publish();
    run(&p, "update -p bar --recursive --overlay-only");
    p.cargo("tree --locked -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3
    ├── bar v1.0.1-0.acme.1 (registry `security`)
    │   └── leaf v1.0.1-0.acme.1 (registry `security`)
    └── baz v1.0.0

"#]])
        .run();

    // Once bar is an overlay, Cargo still needs to refresh the original index.
    let locked = p.read_lockfile();
    let collision = "1.0.1-0.acme.3";
    Package::new("bar", collision).publish();
    Package::new("bar", collision).alternative(true).publish();
    run(&p, "update -p bar --overlay-only");
    assert_eq!(p.read_lockfile(), locked);
}

#[cargo_test]
fn overlay_only_updates_multiple_locked_versions() {
    let p = manual();
    // Both requirements match both locked versions. Each feature needs a different range.
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml") + "\nbar = { version = '>=1', features = ['legacy'] }\n"),
    );
    Package::new("foo", "1.2.3")
        .feature_dep("bar", ">=1", &["modern"])
        .publish();
    Package::new("bar", "1.0.0")
        .feature("legacy", &[])
        .publish();
    Package::new("bar", "2.0.0")
        .feature("modern", &[])
        .publish();
    run(&p, "generate-lockfile");

    Package::new("bar", "1.0.1-0.acme.1")
        .alternative(true)
        .feature("legacy", &[])
        .publish();
    Package::new("bar", "2.0.1-0.acme.1")
        .alternative(true)
        .feature("modern", &[])
        .publish();
    Package::new("bar", "2.0.1")
        .feature("modern", &[])
        .publish();
    Package::new("bar", "2.0.2-0.acme.1")
        .alternative(true)
        .feature("modern", &[])
        .publish();
    run(&p, "update --overlay-only");
    p.cargo("tree --locked -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
├── bar v1.0.1-0.acme.1 (registry `security`)
└── foo v1.2.3
    └── bar v2.0.1-0.acme.1 (registry `security`)

"#]])
        .run();
}

#[cargo_test]
fn overlay_only_with_base_and_overlay_locked() {
    let p = setup();
    // Cargo treats 0.0.3 and 0.0.4-* as separate compatibility ranges.
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml") + "\nbar = { version = '0.0.3', features = ['legacy'] }\n"),
    );
    Package::new("foo", "1.2.3")
        .feature_dep("bar", "0.0.3", &["modern"])
        .publish();
    Package::new("bar", "0.0.3")
        .feature("legacy", &[])
        .publish();
    Package::new("bar", "0.0.4-0.acme.1")
        .alternative(true)
        .feature("modern", &[])
        .publish();
    run(&p, "generate-lockfile");
    let locked = p.read_lockfile();
    Package::new("bar", "0.0.4-0.acme.1").publish();
    run(&p, "update --overlay-only");
    assert_eq!(p.read_lockfile(), locked);

    Package::new("bar", "0.0.4-0.acme.2")
        .alternative(true)
        .feature("modern", &[])
        .publish();
    run(&p, "update --overlay-only");
    p.cargo("tree --locked -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
├── bar v0.0.3
└── foo v1.2.3
    └── bar v0.0.4-0.acme.2 (registry `security`)

"#]])
        .run();
}

#[cargo_test]
fn overlay_only_allows_required_dependency_upgrades() {
    let p = manual();
    Package::new("foo", "1.2.3").dep("bar", "1").publish();
    Package::new("bar", "1.0.0").publish();
    run(&p, "generate-lockfile");
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .dep("bar", "1.1")
        .publish();
    Package::new("bar", "1.1.0").publish();
    run(&p, "update --overlay-only");
    p.cargo("tree --locked -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.acme.1 (registry `security`)
    └── bar v1.1.0

"#]])
        .run();
}

#[cargo_test]
fn manual_update_keeps_locked_overlay_until_newer_upstream_release() {
    let p = manual();
    Package::new("foo", "1.2.3").publish();
    let first = Package::new("foo", "1.2.4-0.fix.1")
        .alternative(true)
        .publish();
    p.cargo("check -Zoverlay-registry --config")
        .arg("source.crates-io.overlay='auto'")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .run();
    assert_overlay(&p, "1.2.4-0.fix.1", &first);
    Package::new("foo", "1.2.4-0.fix.2")
        .alternative(true)
        .publish();
    run(&p, "check --locked");
    p.cargo("update -p foo -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data(str![[r#"
...
[LOCKING] 0 packages to highest compatible versions
[NOTE] downstream release v1.2.4-0.fix.2 available for foo v1.2.4-0.fix.1 (registry `[ROOT]/alternative-registry`)
[HELP] run `cargo update -p foo@1.2.4-0.fix.1 --overlay-only -Zoverlay-registry` to apply downstream releases

"#]])
        .run();
    assert_overlay(&p, "1.2.4-0.fix.1", &first);
    run(&p, "update");
    assert_overlay(&p, "1.2.4-0.fix.1", &first);
    let upstream = Package::new("foo", "1.2.4").publish();
    run(&p, "update");
    assert_upstream(&p, "1.2.4", &upstream);
}

#[cargo_test]
fn locked_provider_survives_a_later_collision_in_the_primary() {
    let p = setup();
    let base = Package::new("foo", "1.2.3").publish();
    let version = "1.2.4-0.acme.1";
    let provider = Package::new("foo", version).alternative(true).publish();
    run(&p, "check");
    let lock = p.read_lockfile();
    assert_overlay(&p, version, &provider);

    Package::new("foo", version)
        .file("src/lib.rs", r#"compile_error!("wrong source");"#)
        .publish();
    run(&p, "check --locked");
    assert_eq!(p.read_lockfile(), lock);
    run(&p, "update -p foo");
    assert_upstream(&p, "1.2.3", &base);
}

#[cargo_test]
fn locked_overlay_requires_the_same_provider() {
    let p = setup();
    let base = Package::new("foo", "1.2.3").publish();
    run(&p, "check");
    assert_upstream(&p, "1.2.3", &base);
    let overlay = Package::new("foo", "1.2.4-0.fix")
        .alternative(true)
        .publish();
    run(&p, "check --locked");
    assert_upstream(&p, "1.2.3", &base);
    run(&p, "update");
    run(&p, "check --locked");
    assert_overlay(&p, "1.2.4-0.fix", &overlay);
    let lock = p.read_lockfile();
    denied(&mut p.cargo("check --locked"));
    p.change_file(".cargo/config.toml", "");
    for command in [
        "check",
        "check --locked",
        "check --offline",
        "check --frozen",
        "update --overlay-only",
    ] {
        denied(
            p.cargo(&format!("{command} -Zoverlay-registry"))
                .masquerade_as_nightly_cargo(&["overlay-registry"]),
        );
    }
    p.change_file(
        ".cargo/config.toml",
        r#"
        [source.crates-io]
        overlay-with = "other"
        [source.other]
        registry = "https://example.invalid/index.git"
    "#,
    );
    denied(
        p.cargo("check -Zoverlay-registry")
            .masquerade_as_nightly_cargo(&["overlay-registry"]),
    );
    assert_eq!(p.read_lockfile(), lock);
    p.change_file(".cargo/config.toml", "");
    p.change_file(
        "Cargo.lock",
        &(lock + "\n[metadata]\nowner = \"other-tool\"\n"),
    );
    run(&p, "update foo");
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "foo"
version = "1.2.3"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{base}"

[metadata]
owner = "other-tool"
"#
        ),
    );
}

#[cargo_test]
fn removing_dependency_does_not_require_its_overlay_provider() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    let checksum = Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    run(&p, "generate-lockfile");
    assert_overlay(&p, "1.2.4-0.acme.1", &checksum);

    p.change_file(".cargo/config.toml", "");
    p.change_file(
        "Cargo.toml",
        &cargo_test_support::basic_manifest("consumer", "0.0.0"),
    );
    p.cargo("check").run();
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
[[package]]
name = "consumer"
version = "0.0.0"

"#]],
    );
}

#[cargo_test]
fn direct_and_transitive_dependencies_share_one_overlay() {
    let p = setup();
    Package::new("foo", "1.2.3").dep("bar", "1").publish();
    Package::new("bar", "1.0.0").publish();
    Package::new("leaf", "1.0.0").publish();
    let checksum = Package::new("bar", "1.0.1-0.security")
        .alternative(true)
        .dep("leaf", "1")
        .publish();
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml") + "\nbar = \"1\"\n"),
    );
    run(&p, "check");
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
version = 4

[[package]]
name = "bar"
version = "1.0.1-0.security"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{checksum}"
dependencies = [
 "leaf",
]

[[package]]
name = "consumer"
...
name = "leaf"
version = "1.0.0"
...
"#
        ),
    );
    run(&p, "check --locked");
}

#[cargo_test]
fn overlay_can_require_an_overlay_through_the_primary() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    Package::new("bar", "1.0.0").publish();
    Package::new("bar", "1.0.1-0.acme.1")
        .alternative(true)
        .publish();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .dep("bar", "=1.0.1-0.acme.1")
        .publish();
    run(&p, "check");
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "bar"
version = "1.0.1-0.acme.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
...
name = "foo"
version = "1.2.4-0.acme.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
...
"#]],
    );
    run(&p, "check --locked");
}

#[cargo_test]
fn overlay_redirects_a_dependency_to_a_fork() {
    let p = setup();
    Package::new("bar", "1.0.0").publish();
    Package::new("foo", "1.2.3").dep("bar", "1").publish();
    Package::new("bar-fork", "1.0.1-0.acme.1")
        .alternative(true)
        .file("src/lib.rs", "pub struct Fork;")
        .publish();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .registry_dep("bar-fork", "=1.0.1-0.acme.1")
        .file(
            "src/lib.rs",
            "extern crate bar_fork as bar; pub use bar::Fork;",
        )
        .publish();

    run(&p, "check");
    run(&p, "check --locked");
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "bar-fork"
version = "1.0.1-0.acme.1"
source = "registry+[ROOTURL]/alternative-registry"
checksum = "[..]"
...
name = "foo"
version = "1.2.4-0.acme.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "[..]"
dependencies = [
 "bar-fork",
]

"#]],
    );
}

#[cargo_test]
fn overlay_cannot_depend_on_a_third_registry() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    // Snapshot the primary before publishing bar-fork to the test crates.io index.
    let primary = p.root().join("primary");
    git2::Repository::clone(registry::registry_path().to_url().as_str(), &primary).unwrap();
    p.change_file(
        ".cargo/config.toml",
        &format!(
            r#"
            [registries.primary]
            index = "{primary}"
            [source.primary]
            registry = "{primary}"
            overlay-with = "security"
            [source.security]
            registry = "{security}"
            "#,
            primary = primary.to_url(),
            security = registry::alt_registry_path().to_url(),
        ),
    );
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace(
            "foo = \"1.2.3\"",
            "foo = { version = '1.2.3', registry = 'primary' }",
        ),
    );
    Package::new("bar-fork", "1.0.0").publish();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .dep("bar-fork", "1")
        .publish();

    run(&p, "check");
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.3"
source = "registry+[ROOTURL]/foo/primary"
...
"#]],
    );
}

#[cargo_test]
fn fork_requires_an_exact_downstream_pin() {
    let p = setup();
    let checksum = Package::new("foo", "1.2.3").publish();
    Package::new("bar", "1.0.1-0.acme.1")
        .alternative(true)
        .publish();
    Package::new("bar", "1.0.1").alternative(true).publish();
    for (revision, req) in [("1", "=1.0.1"), ("2", "1.0.1-0.acme.1")] {
        Package::new("foo", &format!("1.2.4-0.acme.{revision}"))
            .alternative(true)
            .registry_dep("bar", req)
            .publish();
    }
    run(&p, "check");
    assert_upstream(&p, "1.2.3", &checksum);
}

#[cargo_test]
fn locked_overlay_rejects_an_ordinary_fork() {
    let p = setup();
    let manifest = p.read_file("Cargo.toml");
    Package::new("foo", "1.2.3").publish();
    Package::new("bar", "1.0.0").alternative(true).publish();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .registry_dep("bar", "=1.0.0")
        .publish();
    // Recreate a lockfile from before forks required a downstream version.
    p.change_file(
        "Cargo.toml",
        &manifest.replace(
            "foo = \"1.2.3\"",
            "foo = { version = '=1.2.4-0.acme.1', registry = 'alternative' }",
        ),
    );
    p.cargo("check").run();
    p.change_file("Cargo.toml", &manifest);
    let lock = p.read_file("Cargo.lock").replace(
        "name = \"foo\"",
        "name = \"foo\"\noverlay-of = \"registry+https://github.com/rust-lang/crates.io-index\"",
    );
    p.change_file("Cargo.lock", &lock);
    p.cargo("check --locked -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_status(101)
        .with_stderr_data(str![[r#"
[ERROR] failed to get `foo` as a dependency of package `consumer v0.0.0 ([ROOT]/foo)`

Caused by:
  locked overlay `foo v1.2.4-0.acme.1 (registry `security`)` must use upstream dependencies or pin forks to exact downstream versions

"#]])
        .run();
}

#[cargo_test]
fn nested_fork_must_not_collide_with_upstream() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    Package::new("leaf", "1.0.1-0.acme.2").publish();
    for n in [1, 2] {
        let version = format!("1.0.1-0.acme.{n}");
        let pin = format!("={version}");
        Package::new("leaf", &version).alternative(true).publish();
        Package::new("bar", &version)
            .alternative(true)
            .registry_dep("leaf", &pin)
            .publish();
        Package::new("foo", &format!("1.2.4-0.acme.{n}"))
            .alternative(true)
            .registry_dep("bar", &pin)
            .publish();
    }
    p.cargo("tree -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.acme.1 (registry `security`)
    └── bar v1.0.1-0.acme.1 (registry `security`)
        └── leaf v1.0.1-0.acme.1 (registry `security`)

"#]])
        .run();
    run(&p, "check --locked --offline");
}

#[cargo_test]
fn upstream_dependencies_keep_their_ordinary_requirements() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .dep("bar", "1")
        .publish();
    Package::new("bar", "1.0.0")
        .registry_dep("leaf", "1")
        .publish();
    Package::new("leaf", "1.0.0").alternative(true).publish();
    p.cargo("tree -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.acme.1 (registry `security`)
    └── bar v1.0.0
        └── leaf v1.0.0 (registry `security`)

"#]])
        .run();
}

#[cargo_test]
fn overlays_can_replace_yanked_or_unavailable_releases() {
    let p = setup();
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml") + "\nbar = \"1.2.3\"\n"),
    );
    Package::new("foo", "1.2.4").yanked(true).publish();
    Package::new("bar", "1.2.4")
        .availability(Package::UNAVAILABLE)
        .publish();
    for name in ["foo", "bar"] {
        Package::new(name, "1.2.3").publish();
        Package::new(name, "1.2.5-0.acme.1")
            .alternative(true)
            .publish();
    }

    p.cargo("check -Zversion-availability -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["version-availability", "overlay-registry"])
        .run();
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "bar"
version = "1.2.5-0.acme.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
...
name = "foo"
version = "1.2.5-0.acme.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "[..]"

"#]],
    );
}

#[cargo_test]
fn offline_resolution_can_use_overlay_without_cached_base() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    p.cargo("check").run();
    Package::new("foo", "1.2.4").publish();
    let overlay = Package::new("foo", "1.2.5-0.acme.1")
        .alternative(true)
        .publish();
    run(&p, "update");
    run(&p, "check --locked");
    assert_overlay(&p, "1.2.5-0.acme.1", &overlay);

    run(&p, "generate-lockfile --offline");
    assert_overlay(&p, "1.2.5-0.acme.1", &overlay);
}

#[cargo_test]
fn skip_stable_unrelated_and_colliding_provider_releases() {
    let p = setup();
    let base = Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.collision").publish();
    for version in [
        "1.9.9",
        "1.9.9-0.fix",
        "1.2.4-alpha.1",
        "1.2.4-fix.1",
        "1.2.4-0.16.0",
        "1.2.4-0.dev3",
        "1.2.4-0.collision",
    ] {
        Package::new("foo", version).alternative(true).publish();
    }
    run(&p, "check");
    assert_upstream(&p, "1.2.3", &base);
}

#[cargo_test]
fn automatic_overlay_selection_requires_an_upstream_release() {
    let p = setup();
    Package::new("foo", "1.2.4-0.fix")
        .alternative(true)
        .publish();
    p.cargo("check -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[ERROR] no matching package named `foo` found
...
"#]])
        .run();
}

#[cargo_test]
fn explicit_path_patch_wins_over_overlay() {
    let p = setup();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    Package::new("foo", "1.2.3").publish();
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml") + "\n[patch.crates-io]\nfoo = { path = \"custom\" }\n"),
    );
    p.change_file(
        "custom/Cargo.toml",
        &cargo_test_support::basic_manifest("foo", "1.2.3"),
    );
    p.change_file("custom/src/lib.rs", "");
    run(&p, "check");
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.3"

"#]],
    );
}

#[cargo_test]
fn explicit_patch_from_provider_is_not_an_overlay() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    let checksum = Package::new("foo", "1.2.4").alternative(true).publish();
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml")
            + r#"
            [patch.crates-io]
            foo = { registry = "alternative", version = "=1.2.4" }
        "#),
    );
    run(&p, "check");
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "foo"
version = "1.2.4"
source = "registry+[ROOTURL]/alternative-registry"
checksum = "{checksum}"
"#
        ),
    );
    p.cargo("check --locked").run();
}

fn denied(cmd: &mut Execs) {
    cmd.with_status(101)
        .with_stderr_data(str![[r#"
...
[..]locked overlay [..] requires `-Zoverlay-registry` or `-Zadvertised-overlay-registry` and a matching `overlay-with` [..]
...
"#]])
        .run();
}

#[cargo_test]
fn install_runs_locked_overlay_only_with_authorized_provider() {
    let p = setup();
    Package::new("foo", "1.2.3")
        .file("src/lib.rs", r#"pub const ORIGIN: &str = "primary";"#)
        .publish();
    let checksum = Package::new("foo", "1.2.4-0.fix.1")
        .file("src/lib.rs", r#"pub const ORIGIN: &str = "provider";"#)
        .alternative(true)
        .publish();

    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();
    assert_overlay(&p, "1.2.4-0.fix.1", &checksum);
    Package::new("consumer", "0.0.0")
        .dep("foo", "1.2.3")
        .file("Cargo.lock", &lock)
        .file(
            "src/main.rs",
            r#"fn main() { println!("{}", foo::ORIGIN); }"#,
        )
        .publish();
    Package::new("foo", "1.2.4")
        .file("src/lib.rs", r#"pub const ORIGIN: &str = "newer";"#)
        .publish();
    p.change_file(".cargo/config.toml", "");
    let home = p.root().join("cold-home");
    let primary = format!(
        "replace-with = 'primary'\n[source.primary]\nregistry = '{}'",
        registry::registry_path().to_url()
    );
    p.change_file(
        "cold-home/config.toml",
        &format!(
            "[source.crates-io]\noverlay-with = 'security'\noverlay = 'manual'\n{primary}\n[source.security]\nregistry = '{}'\n",
            registry::alt_registry_path().to_url()
        ),
    );
    let install = |opts: &str| {
        let mut cmd = p.cargo(&format!(
            "install consumer --force --debug {opts} -Zoverlay-registry"
        ));
        cmd.env("CARGO_HOME", &home)
            .masquerade_as_nightly_cargo(&["overlay-registry"]);
        cmd
    };
    for opts in ["--locked", "", "--offline", "--frozen"] {
        install(opts).run();
        let bin = home
            .join("bin")
            .join(cargo_test_support::install::exe("consumer"));
        p.process(bin).with_stdout_data("provider\n").run();
    }
    p.change_file(
        "cold-home/config.toml",
        &format!("[source.crates-io]\n{primary}"),
    );
    for opts in ["", "--locked", "--offline", "--frozen"] {
        denied(&mut install(opts));
    }
}

#[cargo_test]
fn missing_or_corrupt_overlay_fails_without_upstream_fallback() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    let mut package = Package::new("foo", "1.2.4-0.fix.1");
    package.alternative(true).publish();

    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();
    std::fs::remove_file(package.archive_dst()).unwrap();
    p.cargo("check --locked -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]failed to download [..]
...
"#]])
        .run();
    std::fs::write(package.archive_dst(), "corrupt").unwrap();
    p.cargo("check -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]failed to verify the checksum of [..]
...
"#]])
        .run();
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn direct_registry_dependency_has_no_overlay_of() {
    let p = setup();
    Package::new("foo", "1.2.3+native")
        .alternative(true)
        .publish();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace(
            "foo = \"1.2.3\"",
            r#"foo = { version = "1.2.3", registry = "alternative" }"#,
        ),
    );
    run(&p, "check");
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.3+native"
source = "registry+[ROOTURL]/alternative-registry"
checksum = "[..]"

"#]],
    );
    p.change_file(".cargo/config.toml", "");
    p.cargo("check --locked").run();
}

#[cargo_test]
fn switching_to_a_direct_provider_dependency_removes_overlay_of() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    let checksum = Package::new("foo", "1.2.4-0.fix.1")
        .alternative(true)
        .publish();
    run(&p, "check");
    assert_overlay(&p, "1.2.4-0.fix.1", &checksum);

    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace(
            r#"foo = "1.2.3""#,
            r#"foo = { version = "=1.2.4-0.fix.1", registry = "alternative" }"#,
        ),
    );
    p.change_file(".cargo/config.toml", "");
    p.cargo("check").run();
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "foo"
version = "1.2.4-0.fix.1"
source = "registry+[ROOTURL]/alternative-registry"
checksum = "{checksum}"
"#
        ),
    );
    p.cargo("check --locked").run();
}

#[cargo_test]
fn targeted_update_finds_new_overlay_while_another_is_locked() {
    let p = setup();
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "\nbar = '1'\n"));
    Package::new("foo", "1.2.3").publish();
    Package::new("bar", "1.0.0").publish();
    let foo = Package::new("foo", "1.2.4-0.fix.1")
        .alternative(true)
        .publish();
    run(&p, "check");
    assert_overlay(&p, "1.2.4-0.fix.1", &foo);

    let bar = Package::new("bar", "1.0.1-0.fix.1")
        .alternative(true)
        .publish();
    p.cargo("update -p bar -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data(str![[r#"
...
[ADDING] bar v1.0.1-0.fix.1 (registry `[ROOT]/alternative-registry`) (downstream release)
...
"#]])
        .run();
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "bar"
version = "1.0.1-0.fix.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{bar}"
...
name = "foo"
version = "1.2.4-0.fix.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{foo}"
"#
        ),
    );
}

#[cargo_test]
fn locked_overlay_takes_precedence_over_upstream_fallback() {
    let p = setup();
    // The root accepts either foo version (>=1). Only foo 1.x satisfies bar (^1).
    let manifest = p.read_file("Cargo.toml").replace("1.2.3", ">=1");
    p.change_file("Cargo.toml", &(manifest + "\nbar = '1'\n"));
    Package::new("bar", "1.0.0").dep("foo", "^1").publish();
    let upstream = Package::new("foo", "1.2.3").publish();
    Package::new("foo", "2.0.0").publish();
    let overlay = Package::new("foo", "2.0.1-0.acme.1")
        .alternative(true)
        .publish();

    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "foo"
version = "1.2.3"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{upstream}"

[[package]]
name = "foo"
version = "2.0.1-0.acme.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{overlay}"
"#
        ),
    );
    run(&p, "check --locked");
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn new_direct_dependency_reuses_locked_transitive_overlay() {
    let p = setup();
    Package::new("foo", "1.2.3").dep("bar", "1").publish();
    Package::new("bar", "1.0.0").publish();
    Package::new("bar", "1.0.1-0.acme.1")
        .alternative(true)
        .publish();

    run(&p, "check");
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "\nbar = '1'\n"));
    run(&p, "check");
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
version = 4

[[package]]
name = "bar"
version = "1.0.1-0.acme.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "[..]"

[[package]]
name = "consumer"
...
dependencies = [
 "bar",
 "foo",
]
...
name = "foo"
...
dependencies = [
 "bar",
]

"#]],
    );
}

#[cargo_test]
fn preserve_two_locked_overlays_of_the_same_crate() {
    let p = setup();
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "\nbar = '1'\n"));
    Package::new("bar", "1.0.0").dep("foo", "2").publish();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "2.0.0").publish();
    let first = Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    let second = Package::new("foo", "2.0.1-0.acme.1")
        .alternative(true)
        .publish();
    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "foo"
version = "1.2.4-0.acme.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{first}"

[[package]]
name = "foo"
version = "2.0.1-0.acme.1"
source = "registry+[ROOTURL]/alternative-registry"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{second}"
"#
        ),
    );
    run(&p, "check --locked");
    assert_eq!(p.read_lockfile(), lock);

    Package::new("foo", "1.2.4-0.acme.2")
        .alternative(true)
        .publish();
    run(&p, "update -p foo@1.2.4-0.acme.1 --precise 1.2.4-0.acme.2");
    p.cargo("tree --locked -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
├── bar v1.0.0
│   └── foo v2.0.1-0.acme.1 (registry `security`)
└── foo v1.2.4-0.acme.2 (registry `security`)

"#]])
        .run();
}

#[cargo_test]
fn exact_requirement_with_an_overlay() {
    let p = setup();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.3"),
    );
    let base = Package::new("foo", "1.2.3").publish();
    let checksum = Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    run(&p, "check");
    assert_overlay(&p, "1.2.4-0.acme.1", &checksum);
    run(&p, "check --locked");

    run(&p, "update -p foo --precise 1.2.3");
    assert_upstream(&p, "1.2.3", &base);
    run(&p, "check --locked");
}

#[cargo_test]
fn suggestion_respects_transitive_overlay_range() {
    let p = manual();
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "\nbar = '1'\n"));
    Package::new("bar", "1.0.0")
        .dep("foo", ">=1.2.4-0.acme.1, <=1.2.4-0.acme.2")
        .publish();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    p.cargo("generate-lockfile -Zoverlay-registry --config")
        .arg("source.crates-io.overlay='auto'")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .run();
    let second = Package::new("foo", "1.2.4-0.acme.2")
        .alternative(true)
        .publish();
    Package::new("foo", "1.2.4-0.acme.3")
        .alternative(true)
        .publish();
    p.cargo("update -p foo -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data(str![[r#"
...
[LOCKING] 0 packages to highest compatible versions
[NOTE] downstream release v1.2.4-0.acme.2 available for foo v1.2.4-0.acme.1 (registry `[ROOT]/alternative-registry`)
[HELP] run `cargo update -p foo@1.2.4-0.acme.1 --overlay-only -Zoverlay-registry` to apply downstream releases

"#]])
        .run();
    run(&p, "update -p foo@1.2.4-0.acme.1 --overlay-only");
    assert_overlay(&p, "1.2.4-0.acme.2", &second);
}

#[cargo_test]
fn exact_overlay_requirement_selects_one_revision() {
    let p = setup();
    let version = "1.2.4-0.acme.1";
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml")
            .replace("1.2.3", &format!("={version}")),
    );
    Package::new("foo", "1.2.3").publish();
    let checksum = Package::new("foo", version).alternative(true).publish();
    Package::new("foo", "1.2.4-0.acme.2")
        .alternative(true)
        .publish();
    run(&p, "check");
    assert_overlay(&p, version, &checksum);
    run(&p, "check --locked");
    p.cargo("update -Zoverlay-registry --config")
        .arg("source.crates-io.overlay='manual'")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_stderr_data(str![[r#"
...
[LOCKING] 0 packages to highest compatible versions

"#]])
        .run();
    assert_overlay(&p, version, &checksum);

    std::fs::remove_file(p.root().join("Cargo.lock")).unwrap();
    p.cargo("check -Zoverlay-registry --config")
        .arg("source.crates-io.overlay='manual'")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .run();
    assert_overlay(&p, version, &checksum);
}

#[cargo_test]
fn primary_prerelease_does_not_satisfy_an_exact_base_requirement() {
    let p = manual();
    let upstream = Package::new("foo", "1.2.3").publish();
    let version = "1.2.4-0.acme.1";
    let checksum = Package::new("foo", version).publish();
    run(&p, "generate-lockfile");
    run(&p, &format!("update -p foo --precise {version}"));
    assert_upstream(&p, version, &checksum);
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.3"),
    );
    run(&p, "check");
    assert_upstream(&p, "1.2.3", &upstream);
    p.cargo(&format!(
        "update -p foo --precise {version} -Zoverlay-registry"
    ))
    .masquerade_as_nightly_cargo(&["overlay-registry"])
    .with_status(101)
    .with_stderr_data(str![[r#"
...
[..]`foo@1.2.4-0.acme.1` does not satisfy `=1.2.3`
...
"#]])
    .run();
}

#[cargo_test]
fn overlay_at_the_patch_boundary() {
    let p = setup();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "0.0.3"),
    );
    Package::new("foo", "0.0.3").publish();
    let checksum = Package::new("foo", "0.0.4-0.acme.1")
        .alternative(true)
        .publish();
    run(&p, "check");
    assert_overlay(&p, "0.0.4-0.acme.1", &checksum);
    run(&p, "check --locked");
}

#[cargo_test]
fn changed_requirement_excludes_locked_overlay_base() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    let checksum = Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    run(&p, "check");
    assert_overlay(&p, "1.2.4-0.acme.1", &checksum);

    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", ">1.2.3"),
    );
    let upstream = Package::new("foo", "1.2.4").publish();
    run(&p, "check");
    assert_upstream(&p, "1.2.4", &upstream);
}

#[cargo_test]
fn precise_primary_prerelease_without_an_overlay_registry() {
    let p = setup();
    p.change_file(".cargo/config.toml", "");
    let base = Package::new("foo", "1.2.3").publish();
    let beta = Package::new("foo", "1.2.4-beta.1").publish();
    run(&p, "generate-lockfile");
    assert_upstream(&p, "1.2.3", &base);
    run(&p, "update -p foo --precise 1.2.4-beta.1");
    assert_upstream(&p, "1.2.4-beta.1", &beta);
    run(&p, "check --locked");
    run(&p, "update -p foo --precise 1.2.3");
    assert_upstream(&p, "1.2.3", &base);
}

#[cargo_test]
fn precise_overlay_updates_in_manual_mode() {
    check_precise_updates(manual());
}

#[cargo_test]
fn precise_overlay_updates_in_auto_mode() {
    check_precise_updates(setup());
}

fn check_precise_updates(p: Project) {
    let base = Package::new("foo", "1.2.3").publish();
    p.cargo("generate-lockfile").run();
    let first = Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    let second = Package::new("foo", "1.2.4-0.acme.2")
        .alternative(true)
        .publish();
    let newer = Package::new("foo", "1.2.4").publish();
    Package::new("foo", "1.2.5").publish();

    for (version, checksum, is_overlay) in [
        ("1.2.4-0.acme.1", &first, true),
        ("1.2.4-0.acme.2", &second, true),
        ("1.2.4-0.acme.1", &first, true),
        ("1.2.3", &base, false),
        ("1.2.4-0.acme.2", &second, true),
        ("1.2.4", &newer, false),
    ] {
        run(&p, &format!("update -p foo --precise {version}"));
        if is_overlay {
            assert_overlay(&p, version, checksum);
        } else {
            assert_upstream(&p, version, checksum);
        }
        run(&p, "check --locked");
    }
}

#[cargo_test]
fn missing_precise_overlay_does_not_fall_back() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    run(&p, "check");
    let lock = p.read_lockfile();
    Package::new("foo", "1.2.4").publish();
    p.cargo("update -p foo --precise 1.2.4-0.acme.2 -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]no matching release for `foo@1.2.4-0.acme.2`
...
"#]])
        .run();
    assert_eq!(lock, p.read_lockfile());
}

#[cargo_test]
fn precise_unavailable_overlay_does_not_fall_back_to_the_primary() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();

    let version = "1.2.4-0.acme.1";
    Package::new("foo", version).publish();
    Package::new("foo", version)
        .alternative(true)
        .availability(Package::UNAVAILABLE)
        .publish();
    p.cargo(&format!(
        "update -p foo --precise {version} -Zoverlay-registry -Zversion-availability"
    ))
    .masquerade_as_nightly_cargo(&["overlay-registry", "version-availability"])
    .with_status(101)
    .with_stderr_data(str![[r#"
...
[..]no eligible overlay for `foo@1.2.4-0.acme.1`
...
"#]])
    .run();
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn precise_overlay_cannot_shadow_an_upstream_release() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();

    let version = "1.2.4-0.acme.1";
    Package::new("foo", version).publish();
    Package::new("foo", version).alternative(true).publish();
    Package::new("foo", "1.2.4").publish();
    p.cargo(&format!(
        "update -p foo --precise {version} -Zoverlay-registry"
    ))
    .masquerade_as_nightly_cargo(&["overlay-registry"])
    .with_status(101)
    .with_stderr_data(str![[r#"
...
[..]`foo@1.2.4-0.acme.1` exists in both `https://github.com/rust-lang/crates.io-index` and `[ROOTURL]/alternative-registry`
...
"#]])
    .run();
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn precise_update_matches_the_primary_prerelease_against_the_manifest() {
    let p = manual();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "1.2.4-0"),
    );
    let version = "1.2.4-0.acme.1";
    let primary = Package::new("foo", version).publish();
    run(&p, "generate-lockfile");
    assert_upstream(&p, version, &primary);

    let stable = Package::new("foo", "1.2.4").publish();
    Package::new("foo", "1.2.5").publish();
    run(&p, "update -p foo --precise 1.2.4");
    assert_upstream(&p, "1.2.4", &stable);
}

#[cargo_test]
fn precise_prerelease_from_the_primary_keeps_its_source() {
    let p = manual();
    let base = Package::new("foo", "1.2.3").publish();
    run(&p, "generate-lockfile");

    let version = "1.2.4-0.acme.1";
    let primary = Package::new("foo", version).publish();
    Package::new("foo", "1.2.4-0.other.1")
        .alternative(true)
        .publish();
    p.cargo(&format!(
        "update -p foo --precise {version} -Zoverlay-registry"
    ))
    .masquerade_as_nightly_cargo(&["overlay-registry"])
    .with_stderr_data(str![[r#"
...
[UPDATING] foo v1.2.3 -> v1.2.4-0.acme.1
...
"#]])
    .run();
    let lock = p.read_lockfile();
    assert_upstream(&p, version, &primary);
    run(&p, "check --locked");
    run(&p, "update --overlay-only");
    assert_eq!(p.read_lockfile(), lock);

    run(&p, "update -p foo");
    assert_upstream(&p, "1.2.3", &base);
    run(&p, &format!("update -p foo --precise {version}"));
    run(&p, "update");
    assert_upstream(&p, "1.2.3", &base);

    Package::new("foo", "1.2.4").publish();
    run(&p, &format!("update -p foo --precise {version}"));
    assert_upstream(&p, version, &primary);
    run(&p, "update -p foo --precise 1.2.3");
    assert_upstream(&p, "1.2.3", &base);
}

#[cargo_test]
fn local_tag_with_an_overlay_registry() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.debian.2").publish();
    for version in ["1.2.4-0.debian.1", "1.2.4-0.ubuntu.1"] {
        Package::new("foo", version).alternative(true).publish();
    }
    p.cargo("tree -Zoverlay-registry -Zoverlay-tag -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-registry", "overlay-tag", "overlay-convention"])
        .arg("--config")
        .arg("source.crates-io.overlay-tag='debian'")
        .arg("--config")
        .arg("registries.dummy-registry.overlay-tag='debian'")
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1 (registry `security`)

"#]])
        .run();
}

#[cargo_test]
fn manual_tag_change_keeps_locked_provider_but_limits_updates() {
    let p = manual();
    let upstream = Package::new("foo", "1.2.3").publish();
    let debian = "1.2.4-0.debian.1";
    let ubuntu = "1.2.4-0.ubuntu.1";
    let debian_sum = Package::new("foo", debian).alternative(true).publish();
    let ubuntu_sum = Package::new("foo", ubuntu).alternative(true).publish();
    run(&p, "generate-lockfile");
    run(&p, "update --overlay-only");
    assert_overlay(&p, ubuntu, &ubuntu_sum);

    let tagged = |command: &str| {
        let mut cmd = p.cargo(command);
        cmd.arg("-Zoverlay-registry")
            .arg("-Zoverlay-tag")
            .masquerade_as_nightly_cargo(&["overlay-registry", "overlay-tag"])
            .arg("--config")
            .arg("source.crates-io.overlay-tag='debian'");
        cmd
    };
    tagged("check --locked").run();
    assert_overlay(&p, ubuntu, &ubuntu_sum);
    tagged("update -p foo --overlay-only").run();
    assert_overlay(&p, ubuntu, &ubuntu_sum);
    tagged("update -p foo")
        .with_stderr_data(str![[r#"
...
[NOTE] downstream release v1.2.4-0.debian.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zoverlay-registry -Zoverlay-tag` to apply downstream releases

"#]])
        .run();
    assert_upstream(&p, "1.2.3", &upstream);
    tagged("update -p foo --overlay-only").run();
    assert_overlay(&p, debian, &debian_sum);
}
