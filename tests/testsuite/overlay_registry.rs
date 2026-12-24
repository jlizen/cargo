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
fn precise_primary_prerelease_without_an_overlay_registry() {
    let p = setup();
    p.change_file(".cargo/config.toml", "");
    let base = Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-beta.1").publish();
    run(&p, "generate-lockfile");
    assert_upstream(&p, "1.2.3", &base);
    p.cargo("update -p foo --precise 1.2.4-beta.1 -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .with_status(101)
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[ERROR] failed to select a version for the requirement `foo = "^1.2.3"`
candidate versions found which didn't match: 1.2.4-beta.1
...
"#]])
        .run();
}
