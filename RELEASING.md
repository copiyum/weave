# Release checklist

The repository builds the seven native npm packages, assembles exact tarballs,
smoke-tests CommonJS, ESM, and TypeScript, and publishes from
`.github/workflows/release.yml`.

Before creating the first tag:

1. Confirm `project-weave-core` and `project-weave-lmdb` are still available
   on crates.io. On the first release, the workflow publishes core, waits for
   registry propagation, and then publishes the LMDB crate.
2. Confirm the maintainer account controls the `@project-weave` npm scope and
   configure every package in npm Trusted Publishers for this repository and
   the `release.yml` workflow.
3. Create a protected GitHub environment named `release`, require reviewer
   approval, and add `CARGO_REGISTRY_TOKEN`.
4. Enable immutable GitHub releases and tag protection.
5. Run the `Release benchmarks` and `Long fuzz` workflows successfully.
6. Tag the exact verified commit. The release workflow builds glibc 2.17 GNU
   binaries with napi-cross, musl binaries with Zig, and native macOS/Windows
   binaries before any publish job can start.

Do not publish from a developer workstation. npm artifacts use OIDC trusted
publishing and provenance; crates are published only from the protected release
environment.
