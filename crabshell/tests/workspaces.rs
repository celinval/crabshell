//! Builds each workspace under `fixtures/` through crabshell.
//!
//! Each fixture runs a matrix of crate requests × consumer grants (see
//! [`Scenario`]): without requests, or with the precise requests in its
//! `requests.toml`; under the floor alone, its `sandbox.tight.toml`, or its
//! `sandbox.loose.toml`. A scenario that should work must succeed with every
//! build script printing the same directives as in a baseline build without
//! crabshell. A build script denied an optional env var or file often
//! degrades silently rather than failing, so success alone proves little.
//!
//! The crates under test may be untrusted, so every build, the baseline
//! included, runs inside an outer jail (the `jail` helper from the `probe`
//! package). It confines all of `cargo build`, including proc-macros, which
//! crabshell never sees: no network, and only the toolchain, the fixture and
//! the run's scratch dir are accessible (see [`Scratch`]). Crates are fetched
//! into a fresh `CARGO_HOME` before the jail starts, so no credentials exist
//! to steal.
//!
//! Build scripts can also echo their environment into build output (cc-rs
//! prints each compiler invocation with its full environment), so builds see
//! only a curated environment (see [`outer_env`]) carrying a fake token. The
//! baseline is expected to leak it only where a build script dumps its
//! environment; sandboxed builds must never leak it. Every build is also
//! checked for real secrets from the test's own environment.
//!
//! The fixtures build with the toolchain rustup selects for `fixtures/`, with
//! `RUSTC_BOOTSTRAP=1` for Cargo's unstable `host.runner` hook, and fetch
//! crates. Requests are injected through the `test-requests`
//! feature, and these tests are ignored without it: run them with
//! `cargo test --features test-requests`.

// Without `test-requests`, `check` only explains how to run the tests.
#![cfg_attr(not(feature = "test-requests"), allow(dead_code))]
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

/// Whether crates request permissions, standing in for their own declarations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Requests {
    /// No crate declares anything: the consumer must work out what's needed.
    None,
    /// Every crate requests exactly what it uses (`requests.toml`).
    Precise,
}

/// The consumer policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grants {
    /// No policy: only the default grant (crate-root read).
    Default,
    /// The union of the precise requests (`sandbox.tight.toml`).
    Tight,
    /// A broad policy, e.g. any env var (`sandbox.loose.toml`).
    Loose,
    /// A policy that denies one crate's switch (`sandbox.denied.toml`).
    ///
    /// Outside [`Scenario::ALL`]: a fixture that has one checks it in a test
    /// of its own, which expects the build to fail.
    Denied,
}

/// One cell of the requests × grants matrix.
#[derive(Debug, Clone, Copy)]
struct Scenario {
    requests: Requests,
    grants: Grants,
}

impl Scenario {
    const ALL: [Scenario; 6] = {
        use Grants::*;
        use Requests::*;
        [
            Scenario {
                requests: None,
                grants: Default,
            },
            Scenario {
                requests: None,
                grants: Tight,
            },
            Scenario {
                requests: None,
                grants: Loose,
            },
            Scenario {
                requests: Precise,
                grants: Default,
            },
            Scenario {
                requests: Precise,
                grants: Tight,
            },
            Scenario {
                requests: Precise,
                grants: Loose,
            },
        ]
    };

    fn name(&self) -> String {
        format!("{:?}-{:?}", self.requests, self.grants).to_lowercase()
    }

    /// The `CRABSHELL_CONFIG` for `fixture`. The default grant is an empty config.
    fn config(&self, fixture: &Fixture) -> PathBuf {
        match self.grants {
            Grants::Default => PathBuf::from("/dev/null"),
            Grants::Tight => fixture.dir().join("sandbox.tight.toml"),
            Grants::Loose => fixture.dir().join("sandbox.loose.toml"),
            Grants::Denied => fixture.dir().join("sandbox.denied.toml"),
        }
    }

    /// Whether the build should work, matching the baseline.
    ///
    /// Requests only narrow, so the default column works only for fixtures the
    /// default grant covers; elsewhere it fails or, as when a script falls back
    /// without a tool, differs.
    fn succeeds(&self, fixture: &Fixture) -> bool {
        self.grants != Grants::Default || fixture.default_suffices
    }

    /// Whether `fixture`'s build should leak [`FAKE_TOKEN`].
    ///
    /// Only where a build script dumps its environment and nothing narrows the
    /// loose `*`.
    fn leaks(&self, fixture: &Fixture) -> bool {
        fixture.dumps_env && self.requests == Requests::None && self.grants == Grants::Loose
    }
}

/// A workspace under `fixtures/`.
struct Fixture {
    name: &'static str,
    /// Whether some build script prints its whole environment.
    ///
    /// The baseline then leaks [`FAKE_TOKEN`].
    dumps_env: bool,
    /// Whether the default grant alone covers every build script's needs.
    default_suffices: bool,
    /// Whether a build script runs git on the workspace's repository.
    ///
    /// The fixture then builds from a scratch copy committed to a fresh
    /// repository (see [`Fixture::init_repo`]).
    git_repo: bool,
}

impl Fixture {
    /// Where the fixture builds from.
    fn dir(&self) -> PathBuf {
        match self.git_repo {
            true => Scratch::get().root.join(self.name).join("workspace"),
            false => self.source(),
        }
    }

    /// The fixture under `fixtures/`.
    fn source(&self) -> PathBuf {
        e2e_tests().join(self.name)
    }

    /// Commit a copy of the fixture to a new repository at [`Fixture::dir`].
    ///
    /// The commit's author, committer and dates are fixed, and no user or
    /// system git config applies, so its hash depends only on the fixture's
    /// files.
    fn init_repo(&self) {
        let dir = self.dir();
        copy_dir(&self.source(), &dir);
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .envs(["AUTHOR", "COMMITTER"].into_iter().flat_map(|role| {
                    [
                        (format!("GIT_{role}_NAME"), "crabshell"),
                        (format!("GIT_{role}_EMAIL"), "crabshell@example.com"),
                        (format!("GIT_{role}_DATE"), "2026-01-01T00:00:00Z"),
                    ]
                }))
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}:\n{}",
                output_stderr(&output)
            );
        };
        git(&["init", "--quiet", "--initial-branch=main"]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "--message", "Fixture"]);
    }
}

/// Copy the tree at `from` to `to`.
///
/// Leaves out the `target` dir of a fixture built by hand.
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() == "target" {
            continue;
        }
        let to = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => copy_dir(&entry.path(), &to),
            false => {
                std::fs::copy(entry.path(), to).unwrap();
            }
        }
    }
}

fn e2e_tests() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// A fake credential in every build's environment, to detect leaks.
///
/// Its name matches no grant in the fixtures, so a sandboxed build script can't
/// see it.
const FAKE_TOKEN: (&str, &str) = ("CRABSHELL_FAKE_TOKEN", "crabshell-fake-token-5c1f0e7a");

/// The scratch dir of one test run, recreated when the run starts:
///
/// ```text
/// e2e-run/
///   cargo-home/                  CARGO_HOME, filled by `cargo fetch`
///   home/                        HOME, holding only this distro's machine
///                                facts as the user config, if any
///   tmp/                         TMPDIR
///   <fixture>/baseline-target/   jailed, without crabshell
///   <fixture>/workspace/         the fixture committed to a fresh git
///                                repository, for fixtures that read one
///   <fixture>/<variant>-target/  jailed, through crabshell
/// ```
///
/// Each target dir is built once per run, so Cargo never reuses build-script
/// results from another policy.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn get() -> &'static Scratch {
        static SCRATCH: OnceLock<Scratch> = OnceLock::new();
        SCRATCH.get_or_init(|| {
            let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("e2e-run");
            if root.exists() {
                std::fs::remove_dir_all(&root).unwrap();
            }
            let scratch = Scratch { root };
            for dir in [scratch.cargo_home(), scratch.home(), scratch.tmp()] {
                std::fs::create_dir_all(dir).unwrap();
            }
            scratch.install_host_facts();
            scratch
        })
    }

    fn cargo_home(&self) -> PathBuf {
        self.root.join("cargo-home")
    }

    /// Install this machine's facts as the user config.
    ///
    /// `fixtures/hosts/<ID>-<arch>.toml`, keyed by `/etc/os-release`'s `ID`
    /// and the host architecture, holds what a host needs beyond what
    /// `crabshell-probe` finds, such as Amazon Linux's `pkg-config` wrapper
    /// chain. Other hosts use the probe's output. Keeping either out of the
    /// fixtures' policies keeps those portable.
    fn install_host_facts(&self) {
        let dir = self.home().join(".config/crabshell");
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        let os_release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        let id = os_release.lines().find_map(|line| line.strip_prefix("ID="));
        let facts = id.map(|id| {
            let (id, arch) = (id.trim_matches('"'), std::env::consts::ARCH);
            e2e_tests().join("hosts").join(format!("{id}-{arch}.toml"))
        });
        if let Some(facts) = facts.filter(|facts| facts.is_file()) {
            std::fs::copy(&facts, config).unwrap();
            return;
        }
        // Not `outer_env()`: it needs this scratch dir, which isn't set up yet.
        let output = Command::new(env!("CARGO_BIN_EXE_crabshell-probe"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("RUSTUP_HOME", rustup_home())
            .env("RUSTC", &Toolchain::get().rustc)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "crabshell-probe failed:\n{}",
            output_stderr(&output)
        );
        std::fs::write(config, output.stdout).unwrap();
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }

    fn target(&self, fixture: &Fixture, name: &str) -> PathBuf {
        self.root.join(fixture.name).join(format!("{name}-target"))
    }
}

/// The fixtures' toolchain binaries.
///
/// They're called directly so rustup stays out of the jail.
struct Toolchain {
    cargo: PathBuf,
    rustc: PathBuf,
    rustdoc: PathBuf,
}

impl Toolchain {
    fn get() -> &'static Toolchain {
        static TOOLCHAIN: OnceLock<Toolchain> = OnceLock::new();
        TOOLCHAIN.get_or_init(|| Toolchain {
            cargo: which("cargo"),
            rustc: which("rustc"),
            rustdoc: which("rustdoc"),
        })
    }

    /// The toolchain's root dir, holding `bin/` and `lib/`.
    fn root(&self) -> &Path {
        self.cargo.parent().and_then(Path::parent).unwrap()
    }
}

/// Ask rustup for `tool` in the toolchain it selects for `fixtures/`.
fn which(tool: &str) -> PathBuf {
    let output = Command::new("rustup")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("RUSTUP_HOME", rustup_home())
        .args(["which", tool])
        .current_dir(e2e_tests())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "rustup which {tool}:\n{}",
        output_stderr(&output)
    );
    PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
}

fn rustup_home() -> OsString {
    std::env::var_os("RUSTUP_HOME").unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").expect("HOME is set"))
            .join(".rustup")
            .into()
    })
}

/// The only variables Cargo sees, for every build alike.
///
/// `PATH` is kept for the tools build scripts run (`cc`, `pkg-config`), and
/// `RUSTUP_HOME` for policies that name the toolchain through it.
/// `RUSTC_BOOTSTRAP` lets a stable Cargo take `-Zhost-config`. Every build
/// gets it, so build scripts that read it see the same value in the baseline.
/// `RUSTDOC` is set like `RUSTC`: Cargo otherwise passes build scripts a bare
/// `rustdoc`, which resolves to rustup's proxy, outside the jail.
/// `GIT_CEILING_DIRECTORIES` stops git, run by a crate in `CARGO_HOME`, from
/// finding the repository holding the scratch dir, which the jail can't read.
/// `LIBCLANG_PATH`, when clang is installed, points bindgen at libclang (see
/// [`libclang_dir`]).
/// `CMAKE_POLICY_VERSION_MINIMUM` passes through when the host sets it, to ensure
/// libsamplerate works with CMake 4+.
/// there has to set it.
fn outer_env() -> Vec<(&'static str, OsString)> {
    let scratch = Scratch::get();
    let mut env = vec![
        ("PATH", std::env::var_os("PATH").unwrap_or_default()),
        ("GIT_CEILING_DIRECTORIES", scratch.root.clone().into()),
        ("CARGO_HOME", scratch.cargo_home().into()),
        ("RUSTUP_HOME", rustup_home()),
        ("HOME", scratch.home().into()),
        ("TMPDIR", scratch.tmp().into()),
        ("RUSTC", Toolchain::get().rustc.clone().into()),
        ("RUSTDOC", Toolchain::get().rustdoc.clone().into()),
        ("RUSTC_BOOTSTRAP", "1".into()),
        (FAKE_TOKEN.0, FAKE_TOKEN.1.into()),
    ];
    if let Some(dir) = libclang_dir() {
        env.push(("LIBCLANG_PATH", dir.clone().into()));
    }
    if let Some(value) = std::env::var_os("CMAKE_POLICY_VERSION_MINIMUM") {
        env.push(("CMAKE_POLICY_VERSION_MINIMUM", value));
    }
    env
}

/// The directory holding libclang, as a user would set `LIBCLANG_PATH`.
///
/// Without it, clang-sys searches for libclang by listing `/usr/lib*/*/*`
/// and similar globs, which no policy short of reading all of `/usr` allows.
/// LLVM keeps clang's resource dir at `<libdir>/clang/<version>`, so that's
/// two levels above what `clang -print-resource-dir` prints.
fn libclang_dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let output = Command::new("clang")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .arg("-print-resource-dir")
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let resource_dir = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
        resource_dir.parent()?.parent().map(Path::to_path_buf)
    })
    .as_ref()
}

/// Download `fixture`'s locked dependencies into the scratch `CARGO_HOME`.
///
/// This runs outside the jail, since it needs the network; fetching runs no
/// crate code.
fn fetch(fixture: &Fixture) {
    let output = Command::new(&Toolchain::get().cargo)
        .env_clear()
        .envs(outer_env())
        .args(["fetch", "--locked"])
        .current_dir(fixture.dir())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}: fetch failed:\n{}",
        fixture.name,
        output_stderr(&output)
    );
}

/// How a build is confined.
enum Mode<'a> {
    /// In the jail, without crabshell.
    Baseline,
    /// In the jail, through crabshell.
    Sandboxed(&'a Scenario),
}

/// A finished build of a fixture.
struct Build {
    output: Output,
    /// Whether [`FAKE_TOKEN`]'s value appears in the build's output.
    leaks_fake_token: bool,
}

/// Build `fixture` into `target_dir` in the given mode.
fn build(fixture: &Fixture, target_dir: &Path, mode: &Mode) -> Build {
    // Landlock rules attach to existing files, so the jail can only grant a
    // target dir that already exists.
    std::fs::create_dir_all(target_dir).unwrap();
    let mut cmd = jail(fixture, target_dir);
    cmd.env_clear().envs(outer_env());
    if let Mode::Sandboxed(scenario) = mode {
        let runner = format!("host.runner=[{:?}]", env!("CARGO_BIN_EXE_crabshell"));
        cmd.args([
            "-Zhost-config",
            "-Ztarget-applies-to-host",
            "--config",
            &runner,
        ])
        .env("CRABSHELL_CONFIG", scenario.config(fixture));
        if scenario.requests == Requests::Precise {
            cmd.env("CRABSHELL_REQUESTS", fixture.dir().join("requests.toml"));
        }
    }
    let output = cmd
        .args(["build", "--frozen", "--target-dir"])
        .arg(target_dir)
        .current_dir(fixture.dir())
        .output()
        .unwrap();
    let logs = logs(target_dir, &output);
    assert_no_secrets(target_dir, &logs);
    let leaks_fake_token = logs.iter().any(|log| log.contains(FAKE_TOKEN.1));
    Build {
        output,
        leaks_fake_token,
    }
}

/// A `jail` command that confines a build of `fixture` into `target_dir`.
///
/// It's ready for cargo's arguments.
///
/// The fixture, the fetched crates and `HOME` are read-only, so a build can't
/// tamper with what later builds in the run use.
fn jail(fixture: &Fixture, target_dir: &Path) -> Command {
    let scratch = Scratch::get();
    let toolchain = Toolchain::get();
    let crabshell = PathBuf::from(env!("CARGO_BIN_EXE_crabshell"));
    let jail = crabshell.with_file_name("jail");
    assert!(
        jail.is_file(),
        "missing {}: run `cargo test` from the workspace root",
        jail.display()
    );

    let mut read = vec![
        PathBuf::from("/usr"),
        PathBuf::from("/lib*"),
        toolchain.root().to_path_buf(),
        scratch.cargo_home(),
        scratch.home(),
        fixture.dir(),
        crabshell.clone(),
    ];
    // Cargo runs the toolchain, the host's tools, crabshell itself and the
    // build scripts it compiles into the target dir. `--read` doesn't imply
    // execution, so each of those is granted both.
    let exec = [
        PathBuf::from("/usr"),
        PathBuf::from("/lib*"),
        toolchain.root().to_path_buf(),
        target_dir.to_path_buf(),
        // A crate's own sources hold programs a build runs: a vendored
        // `configure`, or the protoc protoc-bin-vendored ships.
        scratch.cargo_home(),
        crabshell,
    ];
    // git fails when the system config exists but is unreadable.
    let gitconfig = Path::new("/etc/gitconfig");
    if fixture.git_repo && gitconfig.exists() {
        read.push(gitconfig.to_path_buf());
    }
    let write = [
        target_dir.to_path_buf(),
        scratch.tmp(),
        PathBuf::from("/dev/null"),
    ];

    let mut cmd = Command::new(jail);
    // Policies expand globs such as `/lib*` by listing the parent dir. Listing
    // reveals file names, not contents.
    cmd.args(["--list", "/"]);
    for path in read {
        cmd.arg("--read").arg(path);
    }
    // `--write` is write-only: cargo also reads back what it writes.
    for path in write {
        cmd.arg("--read").arg(&path).arg("--write").arg(path);
    }
    for path in exec {
        cmd.arg("--exec").arg(path);
    }
    cmd.arg("--").arg(&toolchain.cargo);
    cmd
}

/// Variables of the test's own environment that look like credentials.
fn secrets() -> Vec<(String, String)> {
    const MARKERS: &[&str] = &[
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "CREDENTIAL",
        "SESSION",
        "AUTH",
        "KEY",
    ];
    std::env::vars()
        .filter(|(key, value)| {
            let key = key.to_uppercase();
            value.len() >= 8 && MARKERS.iter().any(|marker| key.contains(marker))
        })
        .collect()
}

/// Cargo's output and every build script's saved stdout and stderr.
fn logs(target_dir: &Path, output: &Output) -> Vec<String> {
    let mut logs = vec![
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ];
    for run in script_runs(target_dir) {
        for log in [run.stdout, run.stderr] {
            logs.extend(std::fs::read_to_string(log));
        }
    }
    logs
}

/// Fail if a secret from the test's own environment reached `logs`.
///
/// Only the variable's name is reported, never its value.
fn assert_no_secrets(target_dir: &Path, logs: &[String]) {
    for (key, value) in secrets() {
        assert!(
            !logs.iter().any(|log| log.contains(&value)),
            "{}: the value of `{key}` leaked into build output",
            target_dir.display()
        );
    }
}

/// The saved output of one build script run.
struct ScriptRun {
    package: String,
    out_dir: PathBuf,
    stdout: PathBuf,
    stderr: PathBuf,
}

/// Every build script run under `target_dir`, in either of Cargo's layouts.
///
/// Stable Cargo keeps a run's output in `build/<pkg>-<hash>/output`; nightly's
/// new build-dir layout uses `build/<pkg>/<hash>/run/stdout`.
fn script_runs(target_dir: &Path) -> Vec<ScriptRun> {
    let Ok(dirs) = std::fs::read_dir(target_dir.join("debug/build")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dir in dirs {
        let dir = dir.unwrap().path();
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        if dir.join("output").is_file() {
            let package = name.rsplit_once('-').map_or(name.as_str(), |(pkg, _)| pkg);
            out.push(ScriptRun {
                package: package.to_string(),
                out_dir: dir.join("out"),
                stdout: dir.join("output"),
                stderr: dir.join("stderr"),
            });
            continue;
        }
        for unit in std::fs::read_dir(&dir).unwrap() {
            let unit = unit.unwrap().path();
            let run = unit.join("run");
            if run.is_dir() {
                out.push(ScriptRun {
                    package: name.clone(),
                    out_dir: unit.join("out"),
                    stdout: run.join("stdout"),
                    stderr: run.join("stderr"),
                });
            }
        }
    }
    out
}

/// Every build script run's `cargo:` directives, by package.
///
/// A lock can hold two versions of a crate, each running its own script, so a
/// package maps to one block of directives per run, sorted: the order the runs
/// are found in is their build dirs', which differs between hosts.
///
/// Other output is diagnostics, e.g. cc-rs prints each compiler invocation
/// with its full environment, which differs by design under a sandbox.
/// Directives may name files in `OUT_DIR`, whose path differs between builds,
/// so it reads as `<out-dir>`.
fn directives(target_dir: &Path) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for run in script_runs(target_dir) {
        if let Ok(text) = std::fs::read_to_string(&run.stdout) {
            let out_dir = run.out_dir.to_string_lossy();
            let block = text
                .lines()
                .filter(|line| line.starts_with("cargo:"))
                .map(|line| line.replace(&*out_dir, "<out-dir>"))
                .collect::<Vec<_>>()
                .join("\n");
            out.entry(run.package).or_default().push(block);
        }
    }
    for blocks in out.values_mut() {
        blocks.sort();
    }
    out
}

/// Build `fixture` in every [`Scenario`] and check each outcome.
#[cfg(not(feature = "test-requests"))]
fn check(fixture: &Fixture) {
    panic!(
        "{}: the precise-requests scenarios need `--features test-requests`",
        fixture.name
    );
}

/// Build `fixture` in every [`Scenario`] and check each outcome.
#[cfg(feature = "test-requests")]
fn check(fixture: &Fixture) {
    let name = fixture.name;
    let scratch = Scratch::get();
    if fixture.git_repo {
        fixture.init_repo();
    }
    fetch(fixture);

    let baseline_dir = scratch.target(fixture, "baseline");
    let baseline = build(fixture, &baseline_dir, &Mode::Baseline);
    assert!(
        baseline.output.status.success(),
        "{name}: baseline failed:\n{}",
        stderr(&baseline)
    );
    assert_eq!(
        baseline.leaks_fake_token, fixture.dumps_env,
        "{name}: baseline leaks the fake token"
    );
    let expected = directives(&baseline_dir);
    // An unrecognized build-dir layout would make every comparison vacuous.
    assert!(!expected.is_empty(), "{name}: found no build script output");
    assert_requests_cover(fixture, &expected);

    for scenario in &Scenario::ALL {
        let label = format!("{name}/{}", scenario.name());
        let target_dir = scratch.target(fixture, &scenario.name());
        let build = build(fixture, &target_dir, &Mode::Sandboxed(scenario));
        assert_eq!(
            build.leaks_fake_token,
            scenario.leaks(fixture),
            "{label}: fake token leak"
        );
        if scenario.succeeds(fixture) {
            assert!(
                build.output.status.success(),
                "{label}: failed:\n{}",
                stderr(&build)
            );
            assert_eq!(directives(&target_dir), expected, "{label}: output differs");
        } else {
            let works = build.output.status.success() && directives(&target_dir) == expected;
            assert!(
                !works,
                "{label}: expected the build to fail or differ from the baseline"
            );
        }
    }
}

/// Fail unless `requests.toml` lists every package whose build script runs.
///
/// An unlisted package would keep the consumer's full grant, hiding a missing
/// request.
fn assert_requests_cover(fixture: &Fixture, scripts: &BTreeMap<String, Vec<String>>) {
    #[derive(serde::Deserialize)]
    struct Requests {
        package: BTreeMap<String, toml::Value>,
    }
    let text = std::fs::read_to_string(fixture.dir().join("requests.toml")).unwrap();
    let requests: Requests = toml::from_str(&text).unwrap();
    for pkg in scripts.keys() {
        assert!(
            requests.package.contains_key(pkg),
            "{}: requests.toml misses `{pkg}`",
            fixture.name
        );
    }
}

fn stderr(build: &Build) -> String {
    output_stderr(&build.output)
}

fn output_stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn cfg_only() {
    // Its scripts only read TARGET, HOST, CARGO_CFG_* and CARGO_FEATURE_*,
    // which the default covers, or knobs that are unset here. scratch can't
    // empty its OUT_DIR under the default, but that's silent in a fresh build.
    check(&Fixture {
        name: "cfg-only",
        dumps_env: false,
        default_suffices: true,
        git_repo: false,
    });
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn rustc_probe() {
    check(&Fixture {
        name: "rustc-probe",
        dumps_env: false,
        default_suffices: false,
        git_repo: false,
    });
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn system_lib() {
    // libz-sys prints a cc-rs compiler command, whose `Debug` lists the whole
    // environment.
    check(&Fixture {
        name: "system-lib",
        dumps_env: true,
        default_suffices: false,
        git_repo: false,
    });
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn codegen() {
    // The generators find their data through CARGO_MANIFEST_DIR, which the
    // default grant doesn't include. Only its build scripts are reviewed, not
    // its proc-macros, so it doesn't build outside the jail.
    check(&Fixture {
        name: "codegen",
        dumps_env: false,
        default_suffices: false,
        git_repo: false,
    });
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn cc_toolchain() {
    check(&Fixture {
        name: "cc-toolchain",
        dumps_env: false,
        default_suffices: false,
        git_repo: false,
    });
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn vcs_metadata() {
    check(&Fixture {
        name: "vcs-metadata",
        dumps_env: false,
        default_suffices: false,
        git_repo: true,
    });
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn lang_runtime() {
    check(&Fixture {
        name: "lang-runtime",
        dumps_env: false,
        default_suffices: false,
        git_repo: false,
    });
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn protoc() {
    // Its crates aren't reviewed, so they only build in the jail.
    check(&Fixture {
        name: "protoc",
        dumps_env: false,
        default_suffices: false,
        git_repo: false,
    });
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn bindgen() {
    check(&Fixture {
        name: "bindgen",
        dumps_env: false,
        default_suffices: false,
        git_repo: false,
    });
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn network_fetch() {
    // Outside the jail, the scripts would download, and pci-ids would
    // overwrite its own sources. In the jail, the baseline builds offline,
    // through the local copies `.cargo/config.toml` names or the scripts'
    // fallbacks.
    check(&network_fetch_fixture());
}

/// The `network-fetch` fixture, shared by its two tests.
fn network_fetch_fixture() -> Fixture {
    Fixture {
        name: "network-fetch",
        dumps_env: false,
        default_suffices: false,
        git_repo: false,
    }
}

#[test]
#[cfg_attr(
    not(feature = "test-requests"),
    ignore = "needs `--features test-requests`"
)]
fn network_fetch_denied_switch() {
    // Denying one crate's offline switch sends its build script down the
    // download path, where it fails rather than degrading silently. The
    // matrix can't show it: every cell that works grants the switch, and the
    // default column fails earlier, on a rustc probe. So the fixture's
    // `sandbox.denied.toml` grants everything but liteparse-pdfium-sys's
    // `PDFIUM_*`, and the build must fail on that package alone.
    let fixture = network_fetch_fixture();
    let scenario = Scenario {
        requests: Requests::Precise,
        grants: Grants::Denied,
    };
    fetch(&fixture);
    let target_dir = Scratch::get().target(&fixture, "denied");
    let build = build(&fixture, &target_dir, &Mode::Sandboxed(&scenario));
    let stderr = stderr(&build);
    assert!(
        !build.output.status.success(),
        "{}/denied: expected the build to fail:\n{stderr}",
        fixture.name
    );
    // Its download path looks for a cache under HOME first, which the policy
    // doesn't grant either, so it panics before reaching for the network.
    assert!(
        stderr.contains("liteparse-pdfium-sys") && stderr.contains("HOME env var not set"),
        "{}/denied: expected liteparse-pdfium-sys to fail on its download path:\n{stderr}",
        fixture.name
    );
}
