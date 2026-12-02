# Open questions

- **Declared inputs are the cache key.** The contents of declared `read` paths and
  declared `env` vars are the build script's inputs. Enabling `network` disables
  the cache.
- **Glob patterns.** Deferred, and rejected for now. Because the categories are
  named tables rather than a glob, patterns like `*-sys` can be added later
  without competing with a catch-all for precedence.
- **Vendored dependencies are a known gap.** `cargo vendor` puts third-party
  source inside your project, so the `CARGO_HOME` test classifies it as
  `[local]`. The environment alone cannot distinguish a vendored directory from
  a path dependency; resolving this needs the manifest or `cargo metadata`.
- **Classification compares paths as spelled.** A package is local when
  `CARGO_MANIFEST_DIR` doesn't start with `CARGO_HOME`, and neither is
  canonicalized. If they name the same directory differently (e.g. through a
  symlink), a fetched package is classified local, which usually means the
  looser table.
- **Local IPC is reachable.** The network filter allows `AF_UNIX` sockets,
  and the Landlock ruleset enables no scopes, so a script can connect to
  abstract Unix sockets (e.g. an X11 server) and signal the user's other
  processes. Whether it can also connect to named sockets is untested. If it
  can, unconfined local services are reachable: the D-Bus session bus, for
  one, can start a process outside the sandbox.
- **The default grant can exceed a local package's source.** `:manifest_dir`
  is whatever directory holds the manifest. For a root package at the
  workspace root, that is the whole repository, including `.git`, `.env`
  files and `target/`.
- **`read` grants execute.** On the Linux backend, a package may run programs
  it ships without listing them in `exec`. They stay in the same sandbox, but
  the policy doesn't show it.
- **Policy changes don't rerun build scripts.** The policy isn't part of
  Cargo's fingerprint, so after a policy edit, results cached under the old
  policy remain until a clean build.
- **A project lint.** E.g. no absolute machine paths in a checked-in
  `sandbox.toml`; those belong in the user's config.
- **Do declarations need explicit variable names?** A crate's variables come
  from the env vars it requests, lowercased, which costs no syntax but ties
  the name to the knob. `env = [{ name = "OPENSSL_DIR", alias = "ssl" }]`
  would let a crate choose, at the price of a second form for `env` entries.
  Worth adding only if real declarations want a name the knob doesn't give
  them.
- **Diagnostics need a cargo driver.** crabshell reports problems as
  `cargo::warning` lines (no `CRABSHELL_CONFIG`, a user config narrowing a
  project's policy, network granted to `[external]`), but Cargo redirects
  build-script output and only shows warnings for local packages. A
  `cargo crabshell` driver could collect and show them, and also own setting
  `CRABSHELL_CONFIG` and `host.runner`.
- **Value provenance from Cargo.** crabshell rejects crate-chosen env vars
  (`DEP_*`, `CARGO_PKG_*`) in variable definitions by name only. The
  `host.runner` contract could tell the runner which values Cargo injected,
  which would make the check exact. An upstream ask.
- **Per-platform variable values.** The runtime libraries in implicit access
  depend on the *host* (where build scripts run); paths such as a cross
  sysroot's headers depend on the *target*. Variables will need per-host and
  per-target values, perhaps mirroring Cargo's `[host]` and
  `[target.<triple>]` tables. Today only `x86_64-unknown-linux-gnu` has
  defaults for them.
- **What should the default policy grant?** Real build scripts read more than
  `OUT_DIR`: `serde_core` needs `CARGO_PKG_VERSION_PATCH` and `RUSTC`, for
  instance. The default will likely include the variables Cargo sets for build
  scripts, as an explicit list rather than a `CARGO_*` prefix (which would also
  match secrets like `CARGO_REGISTRY_TOKEN`), and read access to the crate's
  own directory. Whether those paths are exposed as relative paths is open.
- **Should `OUT_DIR` be readable by default?** It's write-only today; a
  policy grants read with `:out_dir`. In the
  [experiments](../build-scripts/experiments.md), 5 of 23 build scripts
  needed it: compile probes read back rustc's output (proc-macro2,
  thiserror, rustix), and cc-rs opens its files read-write (libz-sys,
  openssl-sys). rustix didn't fail without it, but silently dropped cfgs.
  Unlike `TMPDIR`, `OUT_DIR` keeps files from earlier runs, so reading it
  makes them inputs. Alternatives to a default are adding it to the `rustc`
  and `cc` grants, or keeping it per crate. `TMPDIR` is write-only too, and
  only gcc needed to read it; the `cc` grant includes it.
- **Default variables for tool discovery.** Tools already define how they're
  found, and grants should follow the same conventions, or `CC=clang` would
  silently fall outside the `cc` grant. Candidates for built-in variables:
  `:cc` from `CC` (then `CC_<target>`, `TARGET_CC`, `HOST_CC`, else `cc`, as
  cc-rs does), `:pkg_config` from `PKG_CONFIG`, and `:pkgconfig_paths` from
  `PKG_CONFIG_PATH`/`PKG_CONFIG_LIBDIR`. Built-in grants would then use them,
  e.g. `exec = [":cc", "as", "ld"]`. Names like `CC_<target>` depend on the
  target, so this ties into per-platform values.
- **Opt-in default grants.** Some named grants are needed by most crates of a
  kind, e.g. `rustc` for compile probes. A one-line opt-in could add such
  grants to every package's default, instead of each policy listing them.
- **Generating machine facts.** crabshell doesn't run host tools during
  builds, but a separate, user-run command (e.g. `crabshell probe`) could run
  the tools' own discovery queries once (`gcc -print-prog-name`,
  `pkg-config --variable pc_path pkg-config`, `ld.so --help`, `readelf` on
  the tools) and write the results to the user config as variables and grant
  extensions. The output stays reviewable and fixed until regenerated, so
  builds stay deterministic. It can go stale after system upgrades (gcc moving
  `cc1` to a new version dir); granting directories rather than versioned
  files limits that. The fixtures' `hosts/*.toml` are hand-written examples of
  such output.
- **Host-conditional configuration.** The policy format can't say "on this kind
  of host, use these grants": the test harness installs a per-distro user
  config (`crabshell/fixtures/hosts/<ID>-<arch>.toml`) from outside. Cargo-style
  `cfg()` tables can't tell distros apart (Amazon Linux and Ubuntu are both
  `x86_64-unknown-linux-gnu`). Options:
  - built-in grants list every distro's entries, and missing programs are
    skipped like missing paths are (today a `exec` entry not on `PATH` is an
    error);
  - conditions on host facts, e.g. `/etc/os-release`'s `ID`, or whether a path
    exists.
- **Composable grants.** A grant can't build on another: `[grant.<name>]` may
  not set `grants`, so nesting is rejected. The fixtures' `cxx` and `clang`
  grants are one `exec` line each and work only because a policy granting them
  also grants `cc`, whose `read` covers the compiler's libraries, the system
  headers and clang's resource dir. That dependency lives in a comment, which
  is how both came to be under-specified. Either every grant stands alone, and
  `cc`-like entries get repeated, or a grant declares what it extends, e.g.
  `inherits = ["cc"]` as Cargo's profiles do. Inheriting raises the questions
  profiles answer too: whether a chain may be longer than one link, how a
  field an inherited grant sets is merged with the inheriting one's, and
  whether a request for the child implies the parent's privileges (it would).
- **Disambiguating grant names.** A grant name resolves from one map for the
  whole build, so a name means the same thing to every package, and a crate's
  `requests = ["python"]` is a bet that the consumer's `python` is the one it
  meant. Nothing detects a mismatch either way: a request for a name the
  consumer defines differently, or not at all, narrows to nothing in silence.
  Two crates that mean different things by one name leave a consumer with no
  good move — define the union and over-grant everyone, or pick one and let
  the other crate quietly lose its access. Cargo's answer for the same problem
  in dependencies is renaming (`package = "..."`), which would let a consumer
  map a crate's requested name onto the grant it actually means, per package.
  The rename belongs on the granting side, where `grants = [...]` already
  decides per package what that package gets:

  ```toml
  [package.rb-sys]
  grants = [{ name = "ruby3", as = "ruby" }]
  ```

  Beside the definition instead (`[grant.ruby3] aliases = ["ruby"]`) it would
  be global, and so couldn't tell two crates apart, which is the case that
  motivates it. What renaming doesn't answer: a request for a name nobody
  defines still narrows away in silence, where it should say so.
- **Forcing a resource the crate didn't declare.** A request only narrows, so
  a consumer cannot add to what a crate asked for, which is what makes
  declarations safe. But a consumer sometimes knows better: with
  `RUSTC_WRAPPER=sccache`, a crate that compiles C through the cc crate needs
  that variable even though its declaration never mentions it, because cc-rs
  reads it on the crate's behalf. The same shape covers a new cc-rs knob, or
  one a crate simply forgot. Today the consumer's only recourse is to stop
  injecting declarations at all. Open: an explicit "grant this even if
  unrequested" field (narrow and auditable, and an opening for widening by
  habit), or declarations being advisory for named grants, with the grant
  carrying what its tool reads — which is what the `cc` grant already tries to
  do, and why `CARGO_MAKEFLAGS` belongs in it.
