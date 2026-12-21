# Security & Code Signing Policy

## Reporting a Vulnerability

If you find a security issue — especially a Hard Blocklist bypass, path traversal / reparse-point traversal bug, DLL hijacking issue, or unsafe service handling — please report it privately using **GitHub Security Advisories** on this repository rather than opening a public issue:

- https://github.com/D9theCoder/windows-gunk-decimator/security/advisories/new

Include reproduction steps (on synthetic paths only) and the `wgd --version` output.

## Code Signing Policy

Free code signing is provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/) (once enrolled and enabled via GitHub Actions).

- **Build Provenance:** All official release binaries are built exclusively from tagged commits in this public repository using GitHub-hosted `windows-latest` runners via [`.github/workflows/release.yml`](.github/workflows/release.yml). Every release also publishes a GitHub Build Provenance Attestation and a `SHA256SUMS.txt` digest.
- **Key Custody:** Private signing keys are managed inside SignPath's Hardware Security Module (HSM). Project maintainers do not have access to raw private key material.
- **Scope of Signed Artifacts:** Only the single first-party executable built from this repository (`wgd-x86_64-windows.exe`) is submitted for signing. Third-party binaries are not signed.
- **Team & Review Roles:**
  - **Committers / Reviewers:** Repository maintainers (`D9theCoder`).
  - **Approvers:** Release signing requests are triggered only from protected `v*` version tags verified against `Cargo.toml` and passing the automated test suite and `--audit-rules` Hard Blocklist check.
- **Privacy & Telemetry:** `wgd` does not collect telemetry, does not phone home, does not run background services, and performs no network requests at runtime.
