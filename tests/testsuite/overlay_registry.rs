//! Resolve overlays from a separate registry and preserve provider identity.

use cargo_test_support::registry::{self, Package};
use cargo_test_support::{Project, project, str};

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
fn latest_overlay_locks_provider_and_checksum() {
    let p = setup();
    let checksum = Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.fix.1")
        .alternative(true)
        .publish();
    Package::new("foo", "1.2.4-0.fix.2")
        .alternative(true)
        .publish();
    run(&p, "check");
    assert_upstream(&p, "1.2.3", &checksum);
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
fn exact_requirement_with_an_overlay() {
    let p = setup();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.3"),
    );
    let upstream = Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.acme.1")
        .alternative(true)
        .publish();
    run(&p, "check");
    assert_upstream(&p, "1.2.3", &upstream);
    run(&p, "check --frozen");
}

#[cargo_test]
fn overlay_at_the_patch_boundary() {
    let p = setup();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "0.0.3"),
    );
    let upstream = Package::new("foo", "0.0.3").publish();
    Package::new("foo", "0.0.4-0.acme.1")
        .alternative(true)
        .publish();
    run(&p, "check");
    assert_upstream(&p, "0.0.3", &upstream);
    run(&p, "check --locked");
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
