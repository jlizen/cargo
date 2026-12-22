//! Supplement a registry without replacing its package identities.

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

fn setup() -> (TestRegistry, Project) {
    registry::init();
    let security = RegistryBuilder::new().alternative().build();
    catalog("{}");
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
    let (_security, p) = setup();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.3+ubuntu.1").archive_release();
    catalog(r#"{"foo":{"1.2.3":"1.2.3+ubuntu.1"}}"#);
    p.cargo("tree")
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
}

#[cargo_test]
fn directory_with_one_distribution_revision() {
    let (_security, p) = setup();
    p.change_file(
        ".cargo/config.toml",
        r#"
        [source.crates-io]
        replace-with = "debian"
        [source.debian]
        directory = "vendor"
    "#,
    );
    p.change_file(
        "vendor/foo/Cargo.toml",
        &cargo_test_support::basic_manifest("foo", "1.2.3+debian.1"),
    );
    p.change_file("vendor/foo/src/lib.rs", "");
    p.change_file("vendor/foo/.cargo-checksum.json", r#"{"files":{}}"#);
    p.cargo("check --offline").run();
    assert!(p.read_lockfile().contains("1.2.3+debian.1"));
}

#[cargo_test]
fn local_registry_with_an_exact_pin() {
    let (_security, p) = setup();
    p.change_file(
        ".cargo/config.toml",
        r#"
        [source.crates-io]
        replace-with = "ubuntu"
        [source.ubuntu]
        local-registry = "../registry"
    "#,
    );
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.3"),
    );
    Package::new("foo", "1.2.3+debian.1.ubuntu.2")
        .local(true)
        .publish();
    p.cargo("check --offline").run();
    assert!(p.read_lockfile().contains("1.2.3+debian.1.ubuntu.2"));
}

fn run(p: &Project, command: &str) {
    p.cargo(&format!("{command} -Zpatch-registry-build-metadata"))
        .masquerade_as_nightly_cargo(&["patch-registry-build-metadata"])
        .run();
}

fn prefer(version: &str) {
    catalog(&format!(r#"{{"foo":{{"1.2.3":"{version}"}}}}"#));
}

#[cargo_test]
fn cold_locked_history_and_explicit_rollback() {
    let (security, p) = setup();
    let base = Package::new("foo", "1.2.3").publish();
    let first = Package::new("foo", "1.2.3+ubuntu.1").archive_release();
    prefer("1.2.3+ubuntu.1");
    run(&p, "check");
    let lock = p.read_lockfile();
    assert!(lock.contains(&first), "{lock}");
    assert!(lock.contains(&format!("registry+{}", security.index_url())));
    let third = Package::new("foo", "1.2.3+ubuntu.3").archive_release();
    prefer("1.2.3+ubuntu.3");
    let home = cargo_test_support::paths::cargo_home();
    std::fs::rename(home.join("registry"), home.join("old-registry")).unwrap();
    p.cargo("clean").run();
    run(&p, "check --locked");
    assert_eq!(p.read_lockfile(), lock);
    run(&p, "check --frozen");
    run(&p, "update");
    assert!(p.read_lockfile().contains(&third));
    run(&p, "update foo@1.2.3+ubuntu.3 --precise 1.2.3+ubuntu.1");
    assert_eq!(p.read_lockfile(), lock);
    run(&p, "update foo --precise 1.2.3");
    assert!(p.read_lockfile().contains(&base));
}

#[cargo_test]
fn keep_upstream_lock_and_prefer_newer_upstream() {
    let (_security, p) = setup();
    let base = Package::new("foo", "1.2.3").publish();
    run(&p, "check");
    let patch = Package::new("foo", "1.2.3+ubuntu.1").archive_release();
    prefer("1.2.3+ubuntu.1");
    run(&p, "check --locked");
    assert!(p.read_lockfile().contains(&base));
    run(&p, "update");
    assert!(p.read_lockfile().contains(&patch));
    let upstream = Package::new("foo", "1.2.4").publish();
    run(&p, "update");
    assert!(p.read_lockfile().contains(&upstream));
}

#[cargo_test]
fn explicit_base_mapping_beats_build_order() {
    let (_security, p) = setup();
    Package::new("foo", "1.2.3+zstd.1.5.5").publish();
    let hash = Package::new("foo", "1.2.3+debian.1.ubuntu.2").archive_release();
    catalog(r#"{"foo":{"1.2.3+zstd.1.5.5":"1.2.3+debian.1.ubuntu.2"}}"#);
    let manifest = p.read_file("Cargo.toml");
    for req in ["=1.2.3", "~1.2.3", "^1.2.3", "=1.2.3+ubuntu.9"] {
        p.change_file("Cargo.toml", &manifest.replace("1.2.3", req));
        run(&p, "generate-lockfile");
        assert!(p.read_lockfile().contains(&hash), "{req}");
    }
}

#[cargo_test]
fn archive_supplies_dependency_graph_and_features() {
    let (_security, p) = setup();
    Package::new("foo", "1.2.3").publish();
    Package::new("bar", "1.0.0").publish();
    Package::new("foo", "1.2.3+ubuntu.1")
        .dep("bar", "1")
        .feature("extra", &[])
        .archive_release();
    prefer("1.2.3+ubuntu.1");
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace(
            "\"1.2.3\"",
            "{ version = \"1.2.3\", features = [\"extra\"] }",
        ),
    );
    run(&p, "check");
    assert!(p.read_lockfile().contains("name = \"bar\""));
    catalog("{}");
    run(&p, "check --locked");
}

#[cargo_test]
fn offline_and_removal() {
    let (_security, p) = setup();
    let upstream = Package::new("foo", "1.2.3").publish();
    let patch = Package::new("foo", "1.2.3+ubuntu.1").archive_release();
    prefer("1.2.3+ubuntu.1");
    run(&p, "check");
    catalog("{}");
    run(&p, "generate-lockfile --offline");
    assert!(p.read_lockfile().contains(&patch));
    run(&p, "check --frozen");
    let lock = p.read_lockfile();
    assert!(lock.contains("cargo-supplementary-v1 "), "{lock}");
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
    assert!(!p.read_lockfile().contains("cargo-supplementary-v1 "));
    assert!(p.read_lockfile().contains(&upstream));
}

#[cargo_test]
fn missing_archive_does_not_silently_fall_back() {
    let (_security, p) = setup();
    Package::new("foo", "1.2.3").publish();
    prefer("1.2.3+ubuntu.1");
    p.cargo("check -Zpatch-registry-build-metadata")
        .masquerade_as_nightly_cargo(&["patch-registry-build-metadata"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
  missing immutable release metadata for [..]
...
"#]])
        .run();
}

fn denied(p: &Project, command: &str) {
    p.cargo(&format!("{command} -Zpatch-registry-build-metadata"))
        .masquerade_as_nightly_cargo(&["patch-registry-build-metadata"])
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
    let (security, p) = setup();
    Package::new("foo", "1.2.3")
        .file("src/lib.rs", r#"pub const ORIGIN: &str = "primary";"#)
        .publish();
    Package::new("foo", "1.2.3+ubuntu.1")
        .file("src/lib.rs", r#"pub const ORIGIN: &str = "provider";"#)
        .archive_release();
    prefer("1.2.3+ubuntu.1");
    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();
    assert!(lock.contains("cargo-supplementary-v1 "), "{lock}");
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
    catalog("{}");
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
    let (_security, p) = setup();
    Package::new("foo", "1.2.3").publish();
    let mut package = Package::new("foo", "1.2.3+ubuntu.1");
    package.archive_release();
    prefer("1.2.3+ubuntu.1");
    run(&p, "generate-lockfile");
    let lock = p.read_lockfile();
    std::fs::remove_file(package.archive_dst()).unwrap();
    p.cargo("check --locked -Zpatch-registry-build-metadata")
        .masquerade_as_nightly_cargo(&["patch-registry-build-metadata"])
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]failed to download [..]
...
"#]])
        .run();
    std::fs::write(package.archive_dst(), "corrupt").unwrap();
    p.cargo("check -Zpatch-registry-build-metadata")
        .masquerade_as_nightly_cargo(&["patch-registry-build-metadata"])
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
    let (_security, p) = setup();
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
    assert!(!lock.contains("cargo-supplementary-v1 "));
    p.change_file(
        "Cargo.lock",
        &(lock + "\n[metadata]\n\"supplementary unrelated\" = \"other-tool\"\n"),
    );
    run(&p, "check --locked");
    p.change_file(".cargo/config.toml", "");
    p.cargo("check --locked").run();
}
