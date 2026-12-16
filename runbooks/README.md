# Operational Runbooks (`runbooks/`)

Day-to-day maintenance and release procedures for `barnacle`.

## Local Release Smoke Check

```shell
just verify
just demo
```

## Cutting a Release

Merging Conventional Commits (`feat:`, `fix:`) to `main` triggers
`.github/workflows/release.yml`, which issues a short-lived GitHub App token
(`RELEASE_APP_ID` / `RELEASE_APP_PRIVATE_KEY`), runs `knope release` to bump
workspace versions in lockstep and update `CHANGELOG.md`, and builds prebuilt
`barnacle` archives plus `SHA256SUMS.txt` across Linux (`musl`), macOS, and
Windows.
