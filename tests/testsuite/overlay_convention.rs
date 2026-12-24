//! Overlays with a shared prerelease prefix.

use cargo_test_support::registry::{Package, RegistryBuilder};
use cargo_test_support::{Project, basic_manifest, project, str};

use crate::prelude::*;

fn consumer(config: &str) -> Project {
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
        .file(".cargo/config.toml", config)
        .build()
}

#[cargo_test]
fn precise_prerelease_and_rollback() {
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-beta.1").publish();
    let p = consumer("[registries.dummy-registry]\noverlay = 'manual'");

    p.cargo("tree -Zprerelease")
        .masquerade_as_nightly_cargo(&["prerelease"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
    p.cargo("update foo --precise 1.2.4-beta.1 -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[UPDATING] foo v1.2.3 -> v1.2.4-beta.1

"#]])
        .run();
    p.cargo("tree --locked -Zprerelease")
        .masquerade_as_nightly_cargo(&["prerelease"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-beta.1

"#]])
        .run();
    p.cargo("update foo --precise 1.2.3 -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[DOWNGRADING] foo v1.2.4-beta.1 -> v1.2.3

"#]])
        .run();
}

#[cargo_test]
fn update_does_not_retain_unrelated_prereleases() {
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-beta.1").publish();
    Package::new("foo", "1.2.4-0.debian.1").publish();
    Package::new("foo", "1.3.0-0.acme.1").publish();
    let p = consumer("");
    for (flag, version) in [
        ("overlay-convention", "1.2.4-beta.1"),
        ("overlay-convention", "1.3.0-0.acme.1"),
        ("prerelease", "1.2.4-beta.1"),
        ("prerelease", "1.2.4-0.debian.1"),
    ] {
        p.cargo("update foo --precise")
            .arg(version)
            .arg(format!("-Z{flag}"))
            .masquerade_as_nightly_cargo(&[flag])
            .run();
        p.assert_file(
            "Cargo.lock",
            format!("...\nname = \"foo\"\nversion = \"{version}\"\n...\n"),
        );
        p.cargo("update")
            .arg(format!("-Z{flag}"))
            .masquerade_as_nightly_cargo(&[flag])
            .run();
        p.assert_file(
            "Cargo.lock",
            str![[r#"
...
name = "foo"
version = "1.2.3"
...
"#]],
        );
    }
}

#[cargo_test]
fn directory_with_only_a_prerelease() {
    let p = consumer(
        r#"
        [source.crates-io]
        replace-with = "debian"

        [source.debian]
        directory = "vendor"
        overlay = "auto"
        "#,
    );
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.3"),
    );
    p.change_file(
        "vendor/foo/Cargo.toml",
        &basic_manifest("foo", "1.2.4-0.debian.1"),
    );
    p.change_file("vendor/foo/src/lib.rs", "");
    p.change_file("vendor/foo/.cargo-checksum.json", r#"{"files":{}}"#);

    p.cargo("tree --offline -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1

"#]])
        .run();
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.4-0.debian.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
...
"#]],
    );

    p.cargo("tree --offline")
        .with_status(101)
        .with_stderr_data(str![[r#"
[ERROR] failed to select a version for the requirement `foo = "=1.2.3"`
candidate versions found which didn't match: 1.2.4-0.debian.1
location searched: directory source `[ROOT]/foo/vendor` (which is replacing registry `crates-io`)
required by package `consumer v0.0.0 ([ROOT]/foo)`
[HELP] if you are looking for the prerelease package it needs to be specified explicitly
    foo = { version = "1.2.4-0.debian.1" }
[NOTE] perhaps a crate was updated and forgotten to be re-vendored?
[NOTE] offline mode (via `--offline`) can sometimes cause surprising resolution failures
[HELP] if this error is too confusing you may wish to retry without `--offline`

"#]])
        .run();
    p.change_file(
        ".cargo/config.toml",
        r#"
        [source.crates-io]
        replace-with = "debian"

        [source.debian]
        directory = "vendor"
        "#,
    );
    p.cargo("update --offline -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --frozen -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1

"#]])
        .run();
}

#[cargo_test]
fn local_registry_selects_composed_revision() {
    for version in [
        "1.2.3",
        "1.2.4-0.debian.2",
        "1.2.4-0.debian.10",
        "1.2.4-0.debian.10.ubuntu.1",
        "1.2.5-rc.1",
    ] {
        Package::new("foo", version).local(true).publish();
    }

    let p = consumer(
        r#"
        [source.crates-io]
        replace-with = "debian"

        [source.debian]
        local-registry = "../registry"
        overlay = "auto"
        "#,
    );
    p.cargo("tree --offline -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.10.ubuntu.1

"#]])
        .run();
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.4-0.debian.10.ubuntu.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
...
"#]],
    );
}

fn auto_consumer() -> Project {
    consumer("[registries.dummy-registry]\noverlay = 'auto'")
}

#[cargo_test]
fn retain_locked_base_until_update() {
    Package::new("foo", "1.2.3").publish();
    let p = auto_consumer();
    p.cargo("generate-lockfile -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    Package::new("foo", "1.2.4-0.debian").publish();
    Package::new("foo", "1.2.5-rc.1").publish();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
    p.cargo("update -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian

"#]])
        .run();
    p.change_file(
        ".cargo/config.toml",
        "[registries.dummy-registry]\noverlay = 'manual'",
    );
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian

"#]])
        .run();
}

#[cargo_test]
fn manual_overlay_update() {
    for version in ["1.2.3", "1.2.4-0.debian.1", "1.2.4-0.debian.2"] {
        Package::new("foo", version).publish();
    }
    let p = consumer("[registries.dummy-registry]\noverlay = 'manual'");
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "bar = '1'\n"));
    Package::new("bar", "1.0.0").dep("foo", "1.2.3").publish();
    for cmd in [
        "update -Zoverlay-convention",
        "update foo -Zoverlay-convention",
        "update bar -Zoverlay-convention",
        "update bar --precise 1.0.0 -Zoverlay-convention",
    ] {
        p.cargo("update foo --precise 1.2.4-0.debian.1 -Zoverlay-convention")
            .masquerade_as_nightly_cargo(&["overlay-convention"])
            .run();
        p.cargo(cmd)
            .masquerade_as_nightly_cargo(&["overlay-convention"])
            .run();
        p.assert_file(
            "Cargo.lock",
            str![[r#"
...
name = "foo"
version = "1.2.4-0.debian.1"
...
"#]],
        );
        p.cargo("update foo --precise 1.2.3 -Zoverlay-convention")
            .masquerade_as_nightly_cargo(&["overlay-convention"])
            .run();
        p.assert_file(
            "Cargo.lock",
            str![[r#"
...
name = "foo"
version = "1.2.3"
...
"#]],
        );
    }

    p.cargo("update foo --precise 1.2.4-0.debian.1 -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    Package::new("foo", "1.2.4").publish();
    p.cargo("update -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[UPDATING] foo v1.2.4-0.debian.1 -> v1.2.4

"#]])
        .run();
}

#[cargo_test]
fn source_opt_in_and_requirement_bounds() {
    Package::new("foo", "1.2.3")
        .dep("exact", "=1.2.3")
        .dep("zero", "0.0.3")
        .dep("inclusive", ">=1.2.3, <=1.2.3")
        .dep("exclusive", ">=1.2.3, <1.2.4")
        .publish();
    for name in ["exact", "inclusive", "exclusive"] {
        Package::new(name, "1.2.3").publish();
        Package::new(name, "1.2.4-0.debian.1").publish();
    }
    Package::new("zero", "0.0.3").publish();
    Package::new("zero", "0.0.4-0.debian.1").publish();
    let p = auto_consumer();
    p.cargo("tree")
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3
    ├── exact v1.2.3
    ├── exclusive v1.2.3
    ├── inclusive v1.2.3
    └── zero v0.0.3

"#]])
        .run();
    p.cargo("update -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3
    ├── exact v1.2.4-0.debian.1
    ├── exclusive v1.2.4-0.debian.1
    ├── inclusive v1.2.4-0.debian.1
    └── zero v0.0.4-0.debian.1

"#]])
        .run();
}

#[cargo_test]
fn opt_in_is_local_to_one_registry() {
    cargo_test_support::registry::init();
    let _alternative = RegistryBuilder::new().alternative().build();
    for version in ["1.2.3", "1.2.4-0.acme.1"] {
        Package::new("foo", version).publish();
        Package::new("bar", version).alternative(true).publish();
    }
    let p = consumer("[registries.alternative]\noverlay = 'auto'");
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml") + "\nbar = { version = '1', registry = 'alternative' }\n"),
    );
    p.cargo("generate-lockfile -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
...
[ADDING] bar v1.2.4-0.acme.1 (registry `alternative`) (downstream release)
[NOTE] downstream release v1.2.4-0.acme.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zoverlay-convention` to apply downstream releases

"#]])
        .run();
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "bar"
version = "1.2.4-0.acme.1"
...
name = "foo"
version = "1.2.3"
...
"#]],
    );
}

#[cargo_test]
fn automatic_selection_requires_an_overlay_label() {
    for version in [
        "1.2.3",
        "1.2.4-0.16.0",
        "1.2.4-0.dev3",
        "1.2.4-0.dev-build.1",
        "1.3.0-0.acme.1",
    ] {
        Package::new("foo", version).publish();
    }
    let p = auto_consumer();
    p.cargo("tree -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
}

#[cargo_test]
fn exact_pin_and_precise_rollback() {
    let p = auto_consumer();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.3"),
    );
    let original = Package::new("foo", "1.2.3").publish();
    let overlay = Package::new("foo", "1.2.4-0.acme.1").publish();
    p.cargo("check -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "foo"
version = "1.2.4-0.acme.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{overlay}"
"#
        ),
    );
    p.cargo("update -p foo --precise 1.2.3 -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[DOWNGRADING] foo v1.2.4-0.acme.1 -> v1.2.3

"#]])
        .run();
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "foo"
version = "1.2.3"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{original}"
"#
        ),
    );
    p.cargo("check --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
}

#[cargo_test]
fn strict_lower_bound() {
    let p = auto_consumer();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", ">1.2.3"),
    );
    Package::new("foo", "1.2.4-0.acme.1").publish();
    p.cargo("check -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[ERROR] failed to select a version for the requirement `foo = ">1.2.3"`
...
"#]])
        .run();
}

#[cargo_test]
fn explicit_revision() {
    let p = auto_consumer();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml")
            .replace("1.2.3", "=1.2.4-0.acme.1"),
    );
    Package::new("foo", "1.2.3").publish();
    let first = Package::new("foo", "1.2.4-0.acme.1").publish();
    Package::new("foo", "1.2.4-0.acme.2").publish();
    p.cargo("check -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.assert_file(
        "Cargo.lock",
        format!(
            r#"...
name = "foo"
version = "1.2.4-0.acme.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{first}"
"#
        ),
    );
    let lock = p.read_lockfile();
    p.cargo("update -Zoverlay-convention --config")
        .arg("registries.dummy-registry.overlay='manual'")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 0 packages to highest compatible versions

"#]])
        .run();
    assert_eq!(lock, p.read_lockfile());
}

#[cargo_test]
fn exact_pin_with_path_patch() {
    let p = consumer("");
    let manifest = p.read_file("Cargo.toml").replace("1.2.3", "=1.2.3");
    p.change_file(
        "Cargo.toml",
        &(manifest + "\n[patch.crates-io]\nfoo = { path = 'fork' }\n"),
    );
    p.change_file("fork/Cargo.toml", &basic_manifest("foo", "1.2.4-0.acme.1"));
    p.change_file("fork/src/lib.rs", "");
    Package::new("foo", "1.2.3").publish();
    p.cargo("tree -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.acme.1 ([ROOT]/foo/fork)

"#]])
        .run();
    p.cargo("check --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
}

#[cargo_test]
fn recursive_overlay_only_update() {
    let p = consumer("");
    Package::new("foo", "1.2.3")
        .dep("bar", "1")
        .dep("baz", "1")
        .publish();
    Package::new("bar", "1.0.0").dep("leaf", "1").publish();
    Package::new("leaf", "1.0.0").publish();
    Package::new("baz", "1.0.0").publish();
    p.cargo("generate-lockfile").run();

    for version in ["1.0.1-0.acme.1", "1.0.1"] {
        Package::new("bar", version).dep("leaf", "1").publish();
        Package::new("leaf", version).publish();
        Package::new("baz", version).publish();
    }

    p.cargo("update -p bar --recursive --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3
    ├── bar v1.0.1-0.acme.1
    │   └── leaf v1.0.1-0.acme.1
    └── baz v1.0.0

"#]])
        .run();
}

#[cargo_test]
fn overlay_only_updates() {
    let p = consumer("");
    Package::new("foo", "1.2.3")
        .dep("bar", "1")
        .dep("baz", "1")
        .publish();
    Package::new("bar", "1.0.0").publish();
    Package::new("baz", "1.0.0").publish();
    p.cargo("generate-lockfile").run();

    Package::new("foo", "1.2.4-0.acme.1")
        .dep("bar", "1")
        .dep("baz", "1")
        .publish();
    Package::new("bar", "1.0.1-0.acme.1").publish();
    Package::new("foo", "1.2.5-0.acme.1").publish();
    Package::new("foo", "1.2.4").publish();
    Package::new("bar", "1.0.1").publish();
    Package::new("baz", "1.0.1-0.dev1.1").publish();
    Package::new("baz", "1.0.1").publish();

    p.cargo("update -p bar --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3
    ├── bar v1.0.1-0.acme.1
    └── baz v1.0.0

"#]])
        .run();

    p.change_file(
        ".cargo/config.toml",
        "[registries.dummy-registry]\noverlay = 'auto'",
    );
    Package::new("bar", "1.0.1-0.acme.2").publish();
    p.cargo("update --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.acme.1
    ├── bar v1.0.1-0.acme.2
    └── baz v1.0.0

"#]])
        .run();
}

#[cargo_test]
fn overlay_can_add_and_upgrade_dependencies() {
    let p = consumer("");
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "\nbar = '1'\n"));
    Package::new("foo", "1.2.3").dep("baz", "1").publish();
    Package::new("baz", "1.0.0").publish();
    Package::new("bar", "1.0.0").publish();
    p.cargo("generate-lockfile").run();
    let locked = p.read_lockfile();

    Package::new("foo", "1.2.4-0.acme.1")
        .dep("bar", "2")
        .dep("baz", "1.1")
        .dep("new-dep", "1")
        .publish();
    Package::new("bar", "1.1.0").publish();
    Package::new("bar", "2.0.0").publish();
    Package::new("baz", "1.1.0").publish();
    Package::new("new-dep", "1.0.0").publish();

    for command in ["update -p foo", "update"] {
        p.change_file("Cargo.lock", &locked);
        p.cargo(command)
            .args(&["--overlay-only", "-Zoverlay-convention"])
            .masquerade_as_nightly_cargo(&["overlay-convention"])
            .run();
        p.cargo("tree --locked -Zoverlay-convention")
            .masquerade_as_nightly_cargo(&["overlay-convention"])
            .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
├── bar v1.0.0
└── foo v1.2.4-0.acme.1
    ├── bar v2.0.0
    ├── baz v1.1.0
    └── new-dep v1.0.0

"#]])
            .run();
    }
}

#[cargo_test]
fn overlay_only_updates_multiple_locked_versions() {
    let p = consumer("");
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
    p.cargo("generate-lockfile").run();

    Package::new("bar", "1.0.1-0.acme.1")
        .feature("legacy", &[])
        .publish();
    Package::new("bar", "2.0.1-0.acme.1")
        .feature("modern", &[])
        .publish();
    Package::new("bar", "2.0.2-0.acme.1")
        .feature("modern", &[])
        .publish();
    p.cargo("update --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
├── bar v1.0.1-0.acme.1
└── foo v1.2.3
    └── bar v2.0.1-0.acme.1

"#]])
        .run();
}

#[cargo_test]
fn overlay_only_skips_an_overlay_requiring_a_shared_upgrade() {
    let p = consumer("");
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "\nbar = '1'\n"));
    Package::new("foo", "1.2.3").dep("bar", "1").publish();
    Package::new("bar", "1.0.0").publish();
    p.cargo("generate-lockfile").run();
    let locked = p.read_lockfile();

    Package::new("foo", "1.2.4-0.acme.1")
        .dep("bar", "1.1")
        .publish();
    Package::new("bar", "1.1.0").publish();
    // The root still accepts bar 1.0, so its query excludes 1.1.
    for command in ["update -p foo", "update"] {
        p.cargo(command)
            .args(&["--overlay-only", "-Zoverlay-convention"])
            .masquerade_as_nightly_cargo(&["overlay-convention"])
            .run();
        assert_eq!(p.read_lockfile(), locked);
    }
}

#[cargo_test]
fn overlay_only_requires_opt_in_and_a_lockfile() {
    let p = consumer("");
    p.cargo("update --overlay-only")
        .with_status(101)
        .with_stderr_data(str![[r#"
[ERROR] `--overlay-only` requires `-Zoverlay-convention`, `-Zoverlay-tag` or `-Zadvertised-overlay-tag`

"#]])
        .run();
    p.cargo("update --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_status(101)
        .with_stderr_data(str![[r#"
[ERROR] applying overlays requires a Cargo.lock file

"#]])
        .run();
}

#[cargo_test]
fn tag_is_not_an_overlay_mode() {
    let p = consumer("[source.crates-io]\noverlay = 'tag'");
    p.cargo("generate-lockfile -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_status(101)
        .with_stderr_data(str![[r#"
[ERROR] error in [ROOT]/foo/.cargo/config.toml: could not load config key `source.crates-io.overlay`

Caused by:
  unknown variant `tag`, expected `auto` or `manual`

"#]])
        .run();
}

fn mixed_registry() {
    for version in [
        "1.2.3",
        "1.2.4-0.debian.1",
        "1.2.4-0.debianish.1",
        "1.2.4-0.ubuntu.1",
        "1.2.4-debian.1",
    ] {
        Package::new("foo", version).publish();
    }
}

fn auto_without_local_tag() -> Project {
    mixed_registry();
    auto_consumer()
}

#[cargo_test]
fn shared_prefix_accepts_any_distribution() {
    let _registry = RegistryBuilder::new().overlay_tag("debian").build();
    let p = auto_without_local_tag();
    p.cargo("tree -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.ubuntu.1

"#]])
        .run();
}

#[cargo_test]
fn missing_tag_does_not_enable_shared_prefix() {
    let p = auto_without_local_tag();
    p.cargo("tree -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
}

#[cargo_test]
fn missing_tag_falls_back_to_enabled_shared_prefix() {
    let p = auto_without_local_tag();
    p.cargo("tree -Zoverlay-tag -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-tag", "overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.ubuntu.1

"#]])
        .run();
}

#[cargo_test]
fn configured_tag_matches_whole_identifiers() {
    mixed_registry();
    let p = consumer("[registries.dummy-registry]\noverlay-tag = 'debian'");
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.3"),
    );
    p.cargo("tree")
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
    p.cargo("update -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .run();
    p.cargo("tree --locked -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1

"#]])
        .run();
}

#[cargo_test]
fn manual_mode_overrides_local_tag() {
    mixed_registry();
    let p = consumer("[registries.dummy-registry]\noverlay = 'manual'\noverlay-tag = 'debian'");
    p.cargo("tree -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
}

#[cargo_test]
fn update_without_tag() {
    mixed_registry();
    let p = consumer("");
    p.cargo("generate-lockfile").run();

    for flag in ["overlay-tag", "advertised-overlay-tag"] {
        let cargo = |cmd: &str| {
            let mut cmd = p.cargo(cmd);
            cmd.arg(format!("-Z{flag}"))
                .masquerade_as_nightly_cargo(&[flag, "overlay-convention"]);
            cmd
        };
        let assert_locked = |version: &str| {
            cargo("tree --locked -p foo")
                .with_stdout_data(format!("foo v{version}\n"))
                .run();
        };

        for mode in ["manual", "auto"] {
            p.change_file(
                ".cargo/config.toml",
                &format!("[registries.dummy-registry]\noverlay = '{mode}'"),
            );
            cargo("update foo --precise 1.2.4-0.ubuntu.1").run();
            cargo("update -Zoverlay-convention").run();
            assert_locked("1.2.4-0.ubuntu.1");
            cargo("update").run();
            assert_locked("1.2.3");
        }
    }
}

#[cargo_test]
fn manual_tag_update() {
    for version in [
        "1.2.3",
        "1.2.4-0.debian.1",
        "1.2.4-0.debian.2",
        "1.2.4-0.ubuntu.1",
    ] {
        Package::new("foo", version).local(true).publish();
    }
    let p = consumer(
        r#"
        [source.crates-io]
        replace-with = "distribution"

        [source.distribution]
        local-registry = "../registry"
        overlay = "manual"
        overlay-tag = "debian"
        "#,
    );
    let cargo = |cmd: &str| {
        let mut cmd = p.cargo(cmd);
        cmd.arg("-Zoverlay-tag")
            .masquerade_as_nightly_cargo(&["overlay-tag"]);
        cmd
    };

    let assert_locked = |version: &str| {
        cargo("tree --locked -p foo")
            .with_stdout_data(format!("foo v{version}\n"))
            .run();
    };

    cargo("generate-lockfile").run();
    cargo("update").run();
    assert_locked("1.2.3");

    cargo("update foo --precise 1.2.4-0.ubuntu.1").run();
    assert_locked("1.2.4-0.ubuntu.1");
    cargo("update foo --overlay-only").run();
    assert_locked("1.2.4-0.ubuntu.1");
    cargo("update foo").run();
    assert_locked("1.2.3");

    cargo("update foo --precise 1.2.4-0.debian.1").run();
    cargo("update").run();
    assert_locked("1.2.4-0.debian.1");

    Package::new("foo", "1.2.4").local(true).publish();
    cargo("update").run();
    assert_locked("1.2.4");
}

#[cargo_test]
fn overlay_only_respects_local_tag_in_manual_mode() {
    mixed_registry();
    let p = consumer("");
    p.cargo("generate-lockfile").run();
    for (config, expected) in [
        ("", "1.2.3"),
        (
            "[registries.dummy-registry]\noverlay = 'manual'\noverlay-tag = 'debian'",
            "1.2.4-0.debian.1",
        ),
    ] {
        p.change_file(".cargo/config.toml", config);
        p.cargo("update --overlay-only -Zoverlay-tag")
            .masquerade_as_nightly_cargo(&["overlay-tag"])
            .run();
        p.cargo("tree --locked -p foo -Zoverlay-tag")
            .masquerade_as_nightly_cargo(&["overlay-tag"])
            .with_stdout_data(format!("foo v{expected}\n"))
            .run();
    }
}

#[cargo_test]
fn dotted_tag_takes_precedence_over_shared_prefix() {
    for version in ["1.2.3", "1.2.4-0.debian.1.ubuntu.2", "1.2.4-0.debian.2"] {
        Package::new("foo", version).local(true).publish();
    }
    let p = consumer(
        r#"
        [source.crates-io]
        replace-with = "ubuntu"

        [source.ubuntu]
        local-registry = "../registry"
        overlay = "auto"
        overlay-tag = "debian.1.ubuntu"
        "#,
    );
    p.cargo("tree --offline -Zoverlay-convention -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-convention", "overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1.ubuntu.2

"#]])
        .run();
}

#[cargo_test]
fn invalid_overlay_tag() {
    mixed_registry();
    let p = consumer("[registries.dummy-registry]\noverlay-tag = 'dev3'");
    p.cargo("generate-lockfile -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]expected a SemVer prerelease with a letters-only first identifier for `overlay-tag`, found `dev3`
...
"#]])
        .run();
}

#[cargo_test]
fn advertised_tag_requires_opt_in_and_keeps_locked_revision() {
    let _registry = RegistryBuilder::new()
        .http_index()
        .overlay_tag("debian")
        .build();
    mixed_registry();
    let p = consumer("");
    p.cargo("tree -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
    p.change_file(
        ".cargo/config.toml",
        "[registries.dummy-registry]\noverlay = 'auto'",
    );
    p.cargo("update -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .run();
    p.cargo("tree --locked -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1

"#]])
        .run();
    p.change_file(".cargo/config.toml", "");
    Package::new("foo", "1.2.4-0.debian.2").publish();
    p.cargo("update -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .run();
    p.cargo("tree --locked -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1

"#]])
        .run();
}

#[cargo_test]
fn manual_update_with_advertised_tag() {
    let _registry = RegistryBuilder::new()
        .http_index()
        .overlay_tag("debian")
        .build();
    mixed_registry();
    let p = consumer("");
    let cargo = |cmd: &str| {
        let mut cmd = p.cargo(cmd);
        cmd.arg("-Zadvertised-overlay-tag")
            .masquerade_as_nightly_cargo(&["advertised-overlay-tag"]);
        cmd
    };
    let assert_locked = |version: &str| {
        cargo("tree --locked -p foo")
            .with_stdout_data(format!("foo v{version}\n"))
            .run();
    };

    cargo("generate-lockfile").run();
    cargo("update --overlay-only").run();
    assert_locked("1.2.4-0.debian.1");
    for config in ["", "[registries.dummy-registry]\noverlay = 'manual'"] {
        p.change_file(".cargo/config.toml", config);
        cargo("update foo --precise 1.2.4-0.ubuntu.1").run();
        assert_locked("1.2.4-0.ubuntu.1");
        cargo("update --overlay-only").run();
        assert_locked("1.2.4-0.ubuntu.1");
        cargo("update foo").run();
        assert_locked("1.2.3");
    }

    p.change_file(
        ".cargo/config.toml",
        "[registries.dummy-registry]\noverlay = 'manual'\noverlay-tag = 'ubuntu'",
    );
    cargo("update foo --precise 1.2.4-0.ubuntu.1").run();
    cargo("update --offline").run();
    assert_locked("1.2.4-0.ubuntu.1");
}

#[cargo_test]
fn advertised_tag_change_applies_on_update() {
    use cargo_test_support::git;
    use cargo_test_support::registry::registry_path;
    use std::fs;

    let _registry = RegistryBuilder::new().overlay_tag("ubuntu").build();
    let p = auto_without_local_tag();
    let cargo = |cmd: &str| {
        let mut cmd = p.cargo(cmd);
        cmd.arg("-Zadvertised-overlay-tag")
            .masquerade_as_nightly_cargo(&["advertised-overlay-tag"]);
        cmd
    };

    cargo("tree -p foo")
        .with_stdout_data("foo v1.2.4-0.ubuntu.1\n")
        .run();

    let config = registry_path().join("config.json");
    let contents = fs::read_to_string(&config).unwrap();
    fs::write(config, contents.replace(r#""ubuntu""#, r#""debian""#)).unwrap();
    let repo = git2::Repository::open(registry_path()).unwrap();
    git::add(&repo);
    git::commit(&repo);
    Package::new("foo", "1.2.4-0.ubuntu.2").publish();

    cargo("tree --locked -p foo")
        .with_stdout_data("foo v1.2.4-0.ubuntu.1\n")
        .run();

    cargo("update --offline").run();
    cargo("tree --frozen -p foo")
        .with_stdout_data("foo v1.2.4-0.ubuntu.1\n")
        .run();

    cargo("update").run();
    cargo("tree --locked -p foo")
        .with_stdout_data("foo v1.2.4-0.debian.1\n")
        .run();
}

#[cargo_test]
fn local_tag_overrides_advertised_tag() {
    let _registry = RegistryBuilder::new().overlay_tag("ubuntu").build();
    mixed_registry();
    let p = consumer("[registries.dummy-registry]\noverlay-tag = 'debian'");
    p.cargo("tree -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1

"#]])
        .run();
}

#[cargo_test]
fn advertised_tag_overrides_shared_prefix() {
    let _registry = RegistryBuilder::new().overlay_tag("debian").build();
    Package::new("foo", "1.2.3").dep("bar", "~1.2.3").publish();
    Package::new("bar", "1.2.4-0.debian.1").publish();
    Package::new("bar", "1.2.4-0.ubuntu.1").publish();
    let p = auto_consumer();
    p.cargo("tree -Zadvertised-overlay-tag -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag", "overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3
    └── bar v1.2.4-0.debian.1

"#]])
        .run();
}

#[cargo_test]
fn missing_advertised_tag_requires_explicit_fallback() {
    let p = auto_without_local_tag();
    p.cargo("tree -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
    p.cargo("update -Zadvertised-overlay-tag -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag", "overlay-convention"])
        .run();
    p.cargo("tree --locked -Zadvertised-overlay-tag -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag", "overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.ubuntu.1

"#]])
        .run();
}

#[cargo_test]
fn invalid_advertised_tag_only_fails_when_used() {
    let _registry = RegistryBuilder::new().overlay_tag("").build();
    mixed_registry();
    let p = consumer("");
    p.cargo("tree -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .run();
    p.change_file(
        ".cargo/config.toml",
        "[registries.dummy-registry]\noverlay = 'auto'",
    );
    p.cargo("update -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
  expected a SemVer prerelease with a letters-only first identifier for `overlay-tag`, found ``
...
"#]])
        .run();
}

#[cargo_test]
fn report_available_overlay_in_manual_mode() {
    let p = consumer("");
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.acme.1").publish();
    Package::new("foo", "1.2.4-0.acme.2").publish();
    Package::new("foo", "1.2.4-0.acme.3").yanked(true).publish();
    Package::new("foo", "1.2.4-rc.1").publish();
    Package::new("foo", "1.2.5-0.acme.1").publish();

    p.cargo("generate-lockfile -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[NOTE] downstream release v1.2.4-0.acme.2 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zoverlay-convention` to apply downstream releases

"#]])
        .run();
    let lock = p.read_lockfile();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[DOWNLOADING] crates ...
[DOWNLOADED] foo v1.2.3 (registry `dummy-registry`)

"#]])
        .run();
    p.cargo("tree --frozen -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data("")
        .run();
    p.cargo("update -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 0 packages to highest compatible versions
[NOTE] downstream release v1.2.4-0.acme.2 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zoverlay-convention` to apply downstream releases

"#]])
        .run();
    assert_eq!(lock, p.read_lockfile());
    p.cargo("update")
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 0 packages to highest compatible versions

"#]])
        .run();
}

#[cargo_test]
fn report_newer_overlay_on_manual_update() {
    let p = consumer("[registries.dummy-registry]\noverlay = 'manual'");
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.acme.1").publish();
    Package::new("foo", "1.2.4-0.acme.2").publish();
    p.cargo("generate-lockfile").run();
    p.cargo("update foo --precise 1.2.4-0.acme.1 -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[UPDATING] foo v1.2.3 -> v1.2.4-0.acme.1

"#]])
        .run();
    let lock = p.read_lockfile();
    p.cargo("update foo -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 0 packages to highest compatible versions
[NOTE] downstream release v1.2.4-0.acme.2 available for foo v1.2.4-0.acme.1
[HELP] run `cargo update -p foo@1.2.4-0.acme.1 --overlay-only -Zoverlay-convention` to apply downstream releases

"#]])
        .run();
    assert_eq!(lock, p.read_lockfile());
    p.cargo("update -p foo@1.2.4-0.acme.1 --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[UPDATING] foo v1.2.4-0.acme.1 -> v1.2.4-0.acme.2 (downstream release)

"#]])
        .run();
    p.cargo("update -p foo@1.2.4-0.acme.2 --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 0 packages to highest compatible versions

"#]])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.acme.2

"#]])
        .run();
}

#[cargo_test]
fn suggestion_respects_transitive_overlay_range() {
    let p = consumer("[registries.dummy-registry]\noverlay = 'manual'");
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "\nbar = '1'\n"));
    Package::new("bar", "1.0.0")
        .dep("foo", ">=1.2.4-0.acme.1, <=1.2.4-0.acme.2")
        .publish();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.acme.1").publish();
    p.cargo("generate-lockfile -Zoverlay-convention --config")
        .arg("registries.dummy-registry.overlay='auto'")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    Package::new("foo", "1.2.4-0.acme.2").publish();
    Package::new("foo", "1.2.4-0.acme.3").publish();
    for cmd in ["update -p foo", "update -p bar"] {
        p.cargo(cmd)
            .arg("-Zoverlay-convention")
            .masquerade_as_nightly_cargo(&["overlay-convention"])
            .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 0 packages to highest compatible versions
[NOTE] downstream release v1.2.4-0.acme.2 available for foo v1.2.4-0.acme.1
[HELP] run `cargo update -p foo@1.2.4-0.acme.1 --overlay-only -Zoverlay-convention` to apply downstream releases

"#]])
            .run();
    }
    p.cargo("update -p foo@1.2.4-0.acme.1 --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
├── bar v1.0.0
│   └── foo v1.2.4-0.acme.2
└── foo v1.2.4-0.acme.2

"#]])
        .run();
}

#[cargo_test]
fn report_downstream_release_when_syncing_a_changed_manifest() {
    let p = consumer("");
    Package::new("foo", "1.2.3").publish();
    p.cargo("generate-lockfile").run();

    Package::new("bar", "1.0.0").publish();
    Package::new("bar", "1.0.1-0.acme.1").publish();
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "bar = '1'\n"));
    p.cargo("tree -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
...
[ADDING] bar v1.0.0
[NOTE] downstream release v1.0.1-0.acme.1 available for bar v1.0.0
[HELP] run `cargo update -p bar@1.0.0 --overlay-only -Zoverlay-convention` to apply downstream releases
...
"#]])
        .run();
}

#[cargo_test]
fn one_update_hint_for_multiple_downstream_releases() {
    let p = consumer("");
    p.change_file("Cargo.toml", &(p.read_file("Cargo.toml") + "bar = '1'\n"));
    for name in ["foo", "bar"] {
        Package::new(name, "1.2.3").publish();
        Package::new(name, "1.2.4-0.acme.1").publish();
    }
    p.cargo("generate-lockfile -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 2 packages to highest compatible versions
[NOTE] downstream release v1.2.4-0.acme.1 available for bar v1.2.3
[NOTE] downstream release v1.2.4-0.acme.1 available for foo v1.2.3
[HELP] run `cargo update --overlay-only -Zoverlay-convention` to apply downstream releases

"#]])
        .run();
    p.cargo("update --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
├── bar v1.2.4-0.acme.1
└── foo v1.2.4-0.acme.1

"#]])
        .run();
}

#[cargo_test]
fn manual_notice_respects_local_tag() {
    mixed_registry();
    let p = consumer("[registries.dummy-registry]\noverlay = 'manual'\noverlay-tag = 'debian'");
    p.cargo("generate-lockfile -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[NOTE] downstream release v1.2.4-0.debian.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zoverlay-tag` to apply downstream releases

"#]])
        .run();
    p.cargo("update -p foo@1.2.3 --overlay-only -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[UPDATING] foo v1.2.3 -> v1.2.4-0.debian.1 (downstream release)

"#]])
        .run();
    p.cargo("tree --locked -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1

"#]])
        .run();
}

#[cargo_test]
fn missing_local_tag_needs_convention_for_notice() {
    mixed_registry();
    let p = consumer("");
    p.cargo("generate-lockfile -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version

"#]])
        .run();
    p.cargo("update -Zoverlay-tag -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-tag", "overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 0 packages to highest compatible versions
[NOTE] downstream release v1.2.4-0.ubuntu.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zoverlay-convention -Zoverlay-tag` to apply downstream releases

"#]])
        .run();
    p.cargo("update -p foo@1.2.3 --overlay-only -Zoverlay-convention -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-convention", "overlay-tag"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-convention", "overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.ubuntu.1

"#]])
        .run();
}

#[cargo_test]
fn manual_notice_respects_advertised_tag() {
    let (tx, requests) = std::sync::mpsc::channel();
    let _registry = RegistryBuilder::new()
        .add_responder("/index/config.json", move |req, server| {
            tx.send(()).unwrap();
            server.index(req)
        })
        .http_index()
        .overlay_tag("debian")
        .build();
    mixed_registry();
    let p = consumer("");
    p.cargo("generate-lockfile -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[NOTE] downstream release v1.2.4-0.debian.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zadvertised-overlay-tag` to apply downstream releases

"#]])
        .run();
    // The diagnostic reuses the registry configuration read for the index.
    assert_eq!(requests.try_iter().count(), 1);
    p.cargo("update -p foo@1.2.3 --overlay-only -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[UPDATING] foo v1.2.3 -> v1.2.4-0.debian.1 (downstream release)

"#]])
        .run();
    p.cargo("tree --locked -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1

"#]])
        .run();
}

#[cargo_test]
fn manual_notice_prefers_a_local_tag_and_keeps_all_flags() {
    let _registry = RegistryBuilder::new().overlay_tag("ubuntu").build();
    mixed_registry();
    let p = consumer("[registries.dummy-registry]\noverlay = 'manual'\noverlay-tag = 'debian'");
    let flags = [
        "advertised-overlay-tag",
        "overlay-tag",
        "overlay-convention",
    ];
    p.cargo("generate-lockfile -Zadvertised-overlay-tag -Zoverlay-tag -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&flags)
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[NOTE] downstream release v1.2.4-0.debian.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zoverlay-convention -Zoverlay-tag -Zadvertised-overlay-tag` to apply downstream releases

"#]])
        .run();
    p.cargo(
        "update -p foo@1.2.3 --overlay-only -Zoverlay-convention -Zoverlay-tag -Zadvertised-overlay-tag",
    )
    .masquerade_as_nightly_cargo(&flags)
    .run();
    p.cargo("tree --locked -Zoverlay-convention -Zoverlay-tag -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&flags)
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.1

"#]])
        .run();
}

#[cargo_test]
fn invalid_tag_does_not_break_manual_reporting() {
    mixed_registry();
    let p = consumer("[registries.dummy-registry]\noverlay = 'manual'\noverlay-tag = 'bad..tag'");
    p.cargo("generate-lockfile -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version

"#]])
        .run();
    p.cargo("update --overlay-only -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]expected a SemVer prerelease with a letters-only first identifier for `overlay-tag`, found `bad..tag`
...
"#]])
        .run();
}

#[cargo_test]
fn report_automatic_downstream_release_on_fresh_resolution() {
    let p = auto_consumer();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.acme.1").publish();
    p.cargo("generate-lockfile -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[ADDING] foo v1.2.4-0.acme.1 (downstream release)

"#]])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.acme.1

"#]])
        .with_stderr_data(str![[r#"
[DOWNLOADING] crates ...
[DOWNLOADED] foo v1.2.4-0.acme.1 (registry `dummy-registry`)

"#]])
        .run();
}

#[cargo_test]
fn report_automatic_downstream_release_with_overlay_tag() {
    mixed_registry();
    let p = consumer("[registries.dummy-registry]\noverlay-tag = 'debian'");
    p.cargo("generate-lockfile -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[ADDING] foo v1.2.4-0.debian.1 (downstream release) (available: v1.2.4-debian.1)

"#]])
        .run();
}

#[cargo_test]
fn report_automatic_downstream_release_with_advertised_overlay_tag() {
    let _registry = RegistryBuilder::new().overlay_tag("debian").build();
    mixed_registry();
    let p = auto_consumer();
    p.cargo("generate-lockfile -Zadvertised-overlay-tag")
        .masquerade_as_nightly_cargo(&["advertised-overlay-tag"])
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[ADDING] foo v1.2.4-0.debian.1 (downstream release) (available: v1.2.4-debian.1)

"#]])
        .run();
}

#[cargo_test]
fn update_hint_targets_the_version_with_a_downstream_release() {
    let p = consumer("");
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml") + "foo2 = { package = 'foo', version = '2' }\n"),
    );
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "2.0.0").publish();
    Package::new("foo", "1.2.4-0.acme.1").publish();

    p.cargo("generate-lockfile -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
...
[NOTE] downstream release v1.2.4-0.acme.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zoverlay-convention` to apply downstream releases

"#]])
        .run();
    p.cargo("update -p foo@1.2.3 --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
├── foo v1.2.4-0.acme.1
└── foo v2.0.0

"#]])
        .run();
}

#[cargo_test]
fn update_hint_disambiguates_identical_versions_from_different_registries() {
    cargo_test_support::registry::init();
    let _alternative = RegistryBuilder::new().alternative().build();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.3").alternative(true).publish();
    Package::new("foo", "1.2.4-0.acme.1").publish();
    let p = consumer("");
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml")
            + "foo2 = { package = 'foo', version = '1', registry = 'alternative' }\n"),
    );

    p.cargo("generate-lockfile -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stderr_data(str![[r#"
...
[NOTE] downstream release v1.2.4-0.acme.1 available for foo v1.2.3
[HELP] run `cargo update -p registry+https://github.com/rust-lang/crates.io-index#foo@1.2.3 --overlay-only -Zoverlay-convention` to apply downstream releases

"#]])
        .run();
    p.cargo("update -p registry+https://github.com/rust-lang/crates.io-index#foo@1.2.3 --overlay-only -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .run();
    p.cargo("tree --locked -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-convention"])
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
├── foo v1.2.3 (registry `alternative`)
└── foo v1.2.4-0.acme.1

"#]])
        .run();
}
