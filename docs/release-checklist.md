# Release checklist

1. Start a release preparation branch from a clean, current `dev`.
   Choose a SemVer-compatible prerelease version such as `0.2.0-alpha`.
   Wait to create the tag until step 5. Confirm `gh` is installed and
   authenticated before starting the GitHub publishing steps.
2. Update `version` under `[workspace.package]` in `Cargo.toml`, refresh the root package entry in
   `Cargo.lock`, and add the dated release section to `CHANGELOG.md`. Verify that
   the lockfile contains no unrelated dependency changes. Build the changelog
   from the net changes between the previous release on `main` and the release
   candidate (`git diff <previous-main-sha> HEAD`). Include only changes since that release and do not
   rewrite a published section.
3. Run the [development checks](development.md#project-basics) and
   `.\scripts\build_release.cmd`. Smoke-test startup, tray behavior, settings
   persistence beside the executable, process-state restoration, and power-plan
   restoration on Windows. Confirm personal tooling, settings, logs, credentials,
   and signing material are absent from tracked files and release artifacts. If UI
   automation is unavailable, obtain the user's explicit smoke-test confirmation
   before tagging.
   Review [runtime evidence](performance.md#certification) for affected workloads.
   Record unresolved regressions and missing measurements. Milestone 9 certification
   requires the three-checkpoint comparison and recovery evidence.
4. Submit the release preparation through a [validated PR to `dev`](development.md#branch-workflow).
   Recheck the changelog against the merged `dev` and wait for CI to pass.
   Only with explicit release authorization, promote `dev` to `main` through a PR.
   Keep `dev` and wait for CI to pass on the final `main` commit.
5. Create and push an annotated tag on that final `main` commit. Never create
   the release tag on `dev`:

   ```powershell
   git tag -a v0.2.0-alpha -m "Winderust v0.2.0-alpha"
   git push origin v0.2.0-alpha
   ```

6. The `Draft Release` workflow validates the tag against Cargo metadata,
   repeats verification, builds the executable, and creates a draft prerelease
   with a ZIP and a separate SHA-256 file. The ZIP contains `winderust.exe`,
   `LICENSE`, `README.md`, and `CHANGELOG.md`. Release workflows are uncached and
   may take significantly longer than regular CI. Confirm the workflow succeeded
   and verify the checksum, ZIP contents, embedded executable version, and any
   signing step and its resulting checksum. When a trusted signing process is
   available, sign the draft executable, rebuild the ZIP and checksum, and verify
   the final assets before publishing. Publish the draft only when the user
   explicitly requests publication or has already approved the complete release flow.
7. After publication, verify the release is a prerelease rather than a draft,
   confirm both assets are available, verify the [update manifest](#update-manifest),
   sync local `main` with `origin/main`, and
   keep `dev` as the integration branch for subsequent work.

Never move or recreate a published tag. If a draft workflow fails, route any fix
through `dev` and repeat the release checks and promotion. Only replace an
unpublished tag if the corrected commit must be the tagged source.

## Update manifest

The [Update manifest workflow](../.github/workflows/updates.yml) rebuilds
[updates.json](https://tatshsiow.github.io/Winderust/updates.json) on publication,
release edits, withdrawals and deletion. It also runs for generator changes on
`main`. Keep Pages configured for GitHub Actions and allow `main` and `v*` tags
in the `github-pages` environment. Only `updates.json` is deployed.

Check that the deployment succeeded and compare the live fields with published
`v<semver>` tags. `stable` is the highest full version with neither a prerelease
flag nor a SemVer prerelease suffix. `pre_release` is the highest version across
both channels. Values omit the leading `v`. A channel without releases is
explicitly `null`. Drafts never qualify.

Run the following checks from the repository root. The live test uses the
desktop WinHTTP client and prints both channel versions.

```powershell
cargo test --locked --manifest-path .github/update-manifest/Cargo.toml --target-dir target/manifest-tool
cargo test --locked --bin winderust live_update_manifest -- --ignored --nocapture
```

If the deployment failed or an older release did not trigger the workflow,
run **Update manifest** manually from `main` and verify the live response again.
Allow for Pages caching before announcing the new version.
