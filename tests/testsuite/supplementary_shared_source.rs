//! Supplement a registry while preserving primary package identities.

use cargo_test_support::registry::{self, Package, RegistryBuilder, TestRegistry};
use cargo_test_support::{Project, git, project, str};

use crate::prelude::*;

fn catalog(data: &str) {
    let path = registry::alt_registry_path();
    std::fs::write(path.join("catalog.json"), data).unwrap();
    let repo = git2::Repository::open(path).unwrap();
    git::add(&repo);
    git::commit(&repo);
}

fn setup(names: &str) -> (TestRegistry, Project) {
    registry::init();
    let security = RegistryBuilder::new().alternative().build();
    catalog(names);
    let p = project()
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
            patches = "security"

            [source.security]
            registry = "{}"
        "#,
                security.index_url()
            ),
        )
        .build();
    (security, p)
}

#[cargo_test]
fn separate_registry_does_not_participate_by_default() {
    let (_security, p) = setup(r#"["foo"]"#);
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-fix.1")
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
    p.cargo(&format!("{command} -Zsupplementary-shared-source"))
        .masquerade_as_nightly_cargo(&["supplementary-shared-source"])
        .run();
}

#[cargo_test]
fn choose_revision_and_keep_source_and_checksum() {
    let (security, p) = setup(r#"["foo"]"#);
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-fix.1")
        .alternative(true)
        .publish();
    let checksum = Package::new("foo", "1.2.4-fix.2")
        .alternative(true)
        .publish();
    run(&p, "check");
    let lock = p.read_lockfile();
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.4-fix.2"
source = "registry+https://github.com/rust-lang/crates.io-index"
...
"#]],
    );
    assert!(
        lock.contains(&format!("= \"registry+{}\"", security.index_url())),
        "{lock}"
    );
    assert!(lock.contains(&checksum), "{lock}");
    Package::new("foo", "1.2.4").publish();
    catalog("[]");
    run(&p, "check --frozen");
    assert_eq!(p.read_lockfile(), lock);
    catalog(r#"["foo"]"#);
    run(&p, "update");
    assert!(p.read_lockfile().contains("version = \"1.2.4\""));
}

#[cargo_test]
fn catalog_refresh_and_removal_of_trust() {
    let (_security, p) = setup("[]");
    let base = Package::new("foo", "1.2.3").publish();
    let patch = Package::new("foo", "1.2.4-fix").alternative(true).publish();
    run(&p, "check");
    assert!(p.read_lockfile().contains(&base));
    catalog(r#"["foo"]"#);
    run(&p, "check --locked");
    assert!(p.read_lockfile().contains(&base));
    run(&p, "update");
    run(&p, "check --locked");
    assert!(p.read_lockfile().contains(&patch));
    run(&p, "generate-lockfile --offline");
    assert!(p.read_lockfile().contains(&patch));
    catalog("[]");
    run(&p, "check --locked");
    assert!(p.read_lockfile().contains(&patch));
    let lock = p.read_lockfile();
    assert!(lock.contains("cargo-overlay-v1 "), "{lock}");
    p.change_file(".cargo/config.toml", "");
    p.cargo("check")
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]locked supplementary release [..] requires its configured provider [..]
...
"#]])
        .run();
    for command in [
        "check",
        "check --locked",
        "check --offline",
        "check --frozen",
    ] {
        denied(&p, command);
    }
    p.change_file(
        ".cargo/config.toml",
        r#"
        [source.crates-io]
        patches = "other"
        [source.other]
        registry = "sparse+https://example.invalid/"
    "#,
    );
    denied(&p, "check");
    assert_eq!(p.read_lockfile(), lock);
    p.change_file(".cargo/config.toml", "");
    run(&p, "update foo");
    assert!(!p.read_lockfile().contains("cargo-overlay-v1 "));
    assert!(p.read_lockfile().contains(&base));
}

#[cargo_test]
fn one_direct_and_transitive_instance() {
    let (_security, p) = setup(r#"["foo","bar"]"#);
    Package::new("foo", "1.2.3").dep("bar", "1").publish();
    Package::new("bar", "1.0.0").publish();
    Package::new("leaf", "1.0.0").publish();
    let checksum = Package::new("bar", "1.0.1-security")
        .alternative(true)
        .dep("leaf", "1")
        .publish();
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml") + "\nbar = \"1\"\n"),
    );
    run(&p, "check");
    let lock = p.read_lockfile();
    assert_eq!(lock.matches("name = \"bar\"").count(), 1, "{lock}");
    assert!(lock.contains(&checksum), "{lock}");
    assert!(lock.contains("name = \"leaf\""));
    catalog("invalid JSON");
    run(&p, "check --locked");
    run(&p, "check --frozen");
}

#[cargo_test]
fn reject_stable_unrelated_and_colliding_candidates() {
    let (_security, p) = setup(r#"["foo"]"#);
    let base = Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-collision").publish();
    for version in ["1.9.9", "1.9.9-beta", "1.2.4-collision"] {
        Package::new("foo", version).alternative(true).publish();
    }
    run(&p, "check");
    assert!(p.read_lockfile().contains(&base));
}

#[cargo_test]
fn unknown_name_cannot_enter_through_catalog() {
    let (_security, p) = setup(r#"["foo"]"#);
    Package::new("foo", "1.2.4-fix").alternative(true).publish();
    p.cargo("check -Zsupplementary-shared-source")
        .masquerade_as_nightly_cargo(&["supplementary-shared-source"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[ERROR] no matching package named `foo` found
...
"#]])
        .run();
}

#[cargo_test]
fn explicit_patch_wins_without_catalog_lookup() {
    let (_security, p) = setup("bad JSON");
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
    assert!(!p.read_lockfile().contains("checksum"));
}

fn denied(p: &Project, command: &str) {
    p.cargo(&format!("{command} -Zsupplementary-shared-source"))
        .masquerade_as_nightly_cargo(&["supplementary-shared-source"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]locked supplementary release [..] requires its configured provider [..]
...
"#]])
        .run();
}

#[cargo_test]
fn install_uses_authorized_published_lock() {
    let (security, p) = setup(r#"["foo"]"#);
    Package::new("foo", "1.2.3")
        .file("src/lib.rs", r#"pub const ORIGIN: &str = "primary";"#)
        .publish();
    Package::new("foo", "1.2.4-fix.1")
        .file("src/lib.rs", r#"pub const ORIGIN: &str = "provider";"#)
        .alternative(true)
        .publish();

    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();
    assert!(lock.contains("cargo-overlay-v1 "), "{lock}");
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
    catalog("[]");
    p.change_file(".cargo/config.toml", "");
    let home = cargo_test_support::paths::cargo_home();
    let config = home.join("config.toml");
    let original = std::fs::read_to_string(&config).unwrap();
    let trusted = original.replace(
        "[source.crates-io]",
        "[source.crates-io]\npatches = 'security'",
    );
    std::fs::write(
        &config,
        format!(
            "{trusted}\n[source.security]\nregistry = '{}'",
            security.index_url()
        ),
    )
    .unwrap();
    for opts in ["", "--locked", "--offline", "--frozen"] {
        run(&p, &format!("install consumer --force --debug {opts}"));
        let bin = home
            .join("bin")
            .join(cargo_test_support::install::exe("consumer"));
        let output = std::process::Command::new(bin).output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), "provider");
    }
    std::fs::write(config, original).unwrap();
    for opts in ["", "--locked", "--offline", "--frozen"] {
        denied(&p, &format!("install consumer --force --debug {opts}"));
    }
}

#[cargo_test]
fn missing_or_corrupt_locked_artifact() {
    let (_security, p) = setup(r#"["foo"]"#);
    Package::new("foo", "1.2.3").publish();
    let mut package = Package::new("foo", "1.2.4-fix.1");
    package.alternative(true).publish();

    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();
    std::fs::remove_file(package.archive_dst()).unwrap();
    p.cargo("check --locked -Zsupplementary-shared-source")
        .masquerade_as_nightly_cargo(&["supplementary-shared-source"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]failed to download [..]
...
"#]])
        .run();
    std::fs::write(package.archive_dst(), "corrupt").unwrap();
    p.cargo("check -Zsupplementary-shared-source")
        .masquerade_as_nightly_cargo(&["supplementary-shared-source"])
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
fn unmarked_alternative_registry_remains_ordinary() {
    let (_security, p) = setup("[]");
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
    let lock = p.read_lockfile();
    assert!(!lock.contains("cargo-overlay-v1 "));
    p.change_file(
        "Cargo.lock",
        &(lock + "\n[metadata]\n\"supplementary unrelated\" = \"other-tool\"\n"),
    );
    run(&p, "check --locked");
    p.change_file(".cargo/config.toml", "");
    p.cargo("check --locked").run();
}

#[cargo_test]
fn locked_provider_survives_late_primary_collision() {
    let (_security, p) = setup(r#"["foo"]"#);
    Package::new("foo", "1.2.3").publish();
    let provider = Package::new("foo", "1.2.4-fix.1")
        .alternative(true)
        .file("src/lib.rs", "pub fn patched() {}")
        .publish();
    p.change_file("src/lib.rs", "pub use foo::patched;");
    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();
    assert!(lock.contains(&provider));
    Package::new("foo", "1.2.4-fix.1").publish();
    catalog("[]");
    let home = cargo_test_support::paths::cargo_home();
    std::fs::rename(home.join("registry"), home.join("old-registry")).unwrap();
    run(&p, "check --locked");
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn primary_and_provider_builds_do_not_share_outputs() {
    let (_security, p) = setup(r#"["foo"]"#);
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-fix.1")
        .alternative(true)
        .file("src/lib.rs", "pub const ORIGIN: &str = \"provider\";")
        .publish();
    p.change_file(
        "src/main.rs",
        r#"fn main() { println!("{}", foo::ORIGIN); }"#,
    );
    p.cargo("run --quiet -Zsupplementary-shared-source")
        .masquerade_as_nightly_cargo(&["supplementary-shared-source"])
        .with_stdout_data("provider\n")
        .run();
    Package::new("foo", "1.2.4-fix.1")
        .file("src/lib.rs", "pub const ORIGIN: &str = \"primary\";")
        .publish();
    p.change_file(".cargo/config.toml", "");
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.4-fix.1"),
    );
    std::fs::remove_file(p.root().join("Cargo.lock")).unwrap();
    p.cargo("run --quiet").with_stdout_data("primary\n").run();
}
