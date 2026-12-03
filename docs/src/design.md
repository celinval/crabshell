# Design overview

## Guidelines

We follow these tenets to guide our design, in priority order:

1. *Security is non-negotiable.* No convenience or speedup may let a build
   script reach more than it was granted.
   The [threat model](threat-model.md) defines whom we trust and what we protect.
2. *Usability drives adoption.* Most build scripts should run with minimal
   annotations, and the policies people do write should survive updates and
   work across build environments.
3. *Precise inputs make builds efficient.* A script can only observe what it
   was granted, so its grants should be precise enough to serve as a sound
   cache key and a spec for remote execution.
4. *Confinement is free.* Sandboxing must not noticeably slow the build or
   need privileged setup.

## Approach

Three layers, each independently useful, that compose into an enforced sandbox
whose policy also names every input a build script can observe.

### 1. Cargo's `host.runner` hook (unstable)

We build on Cargo's accepted, unstable `host.runner` hook
([rust-lang/cargo#16591](https://github.com/rust-lang/cargo/issues/16591)),
which routes each compiled build script through a configured *runner* program
instead of executing it directly — same spirit as `rustc-wrapper`. The runner
gets the build-script executable plus the context Cargo already provides (env +
args), launches it, and Cargo consumes the script's `cargo::` directives from
stdout as usual. The contract with the rest of the build is unchanged.

Because the hook is unstable and meant for experimentation, we adopt it as-is
and propose small upstream refinements if needed, rather than forking. Cargo
stays policy-free — it decides *that* a script runs through a runner; the runner
decides *how* it's confined. (The hook covers build scripts only; proc-macros
can't be wrapped this way, since rustc loads them directly.)

### 2. A sandbox backend

The runner enforces the resolved permissions through a sandbox backend, for
example Landlock, namespaces (e.g. bubblewrap), or seccomp. The policy format
describes what a build script may do, not how it is enforced, so backends can
be swapped or combined without changing it. Platforms without a backend fall
back to no confinement.

The prototype's Linux backend uses Landlock. crabshell restricts its own
process and then execs the build script, which inherits the restriction:

- `read` reads files and lists directories, `write` writes, and `exec` grants
  what `read` does and execution on top: running a program means reading it,
  and running what's in a tree means listing it. So a path in `exec` needs no
  `read` entry, while `read` alone never runs anything. A path needing read
  and write is listed in both. The dynamic loader is granted `exec`
  implicitly, because the kernel runs it to start a dynamically linked script;
  a library needs none, since an executable mapping of a readable file isn't
  an `execve`.
- Unless network is granted, a seccomp filter denies creating IPv4, IPv6 and
  raw packet sockets, so there's no TCP, UDP or DNS; Landlock alone only
  covers TCP. Unlike a network namespace, seccomp needs no user namespace,
  which Ubuntu's AppArmor (since 23.10) and Docker restrict. The filter also
  denies io_uring, which can create sockets without the `socket` syscall, and
  x32-ABI syscalls on x86-64.
- Denied paths are visible but return `EACCES`; they aren't hidden as they
  would be with mount namespaces.

### 3. Declarative permissions

Two inputs feed the runner's policy.

**What the package requests** — in `Cargo.toml`:

```toml
[package.metadata.crabshell]
requests = ["pkg-config", "cc"]            # named grants it may use
read = [":manifest_dir"]                   # its own files
env  = ["OPENSSL_DIR", "OPENSSL_STATIC"]   # knobs it reads
```

Nothing needs listing for what a build script can't run without:
its [implicit access](policy/structure.md)
(`OUT_DIR`, `/dev/null`, a private `TMPDIR`, the dynamic loader and libc).
A field no table sets falls back to the **default grant**:
read access to the package's own directory,
and the build facts `TARGET`, `HOST`, `CARGO_CFG_*` and `CARGO_FEATURE_*`.
Tables can replace it and a request may narrow it.
Everything else must be listed.
Once a crate declares anything, unlisted fields request nothing.

**What the consumer grants** — a top-level `sandbox.toml` sets, per package, what
any build script in the graph is actually allowed. The consumer is the upper
bound: a package's requests are *restrictive*, not permissive, and the effective
set is the intersection of the two. The `sandbox.toml` schema is in the
[policy specification](policy/), kept separate because the policy
surface can evolve without touching the runner mechanism.

### Flow

```text
cargo build
  └─ compiles build.rs → build-script-build
  └─ for each build script (via host.runner):
       runner  ← Cargo invokes runner with the build-script exe + context
       policy  ← limits ∩ (named grant for pkg, else [local] / [external])
       runner applies the sandbox per policy
       runner execs build script inside the sandbox
       Cargo reads cargo:: directives from stdout as usual
```
