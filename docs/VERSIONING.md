# Fork versioning

Current fork version: **0.2.27-t**.

This independent fork uses `-t` as a semver prerelease suffix to distinguish its builds from the original project. The numeric portion follows the upstream release sequence and is incremented for a new fork release.

## Required synchronization

Keep the `meetily` version identical and valid semver in:

- `frontend/src-tauri/Cargo.toml`
- `frontend/package.json`
- `frontend/src-tauri/tauri.conf.json`
- The `meetily` package entry in `Cargo.lock`

A bare trailing `t` (for example, `0.2.27t`) is not valid Cargo or npm semver; use `-t` instead.

## Release process

1. Check the latest published fork and upstream versions before incrementing the numeric portion.
2. Update all version fields and `Cargo.lock` together.
3. Regenerate installers and release tags from `tauri.conf.json`. A local build or installer is not a published GitHub release.
4. Keep historical screenshots and release notes at their original versions.
5. Windows installer tooling may require a numeric-only version. Handle prerelease versions explicitly in that pipeline rather than silently stripping the fork suffix.
