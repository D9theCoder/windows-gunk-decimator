# Security & Code Signing Policy

## Reporting a Vulnerability

If you find a security issue — especially a Hard Blocklist bypass, path traversal / reparse-point traversal bug, DLL hijacking issue, or unsafe service handling — please report it privately using **GitHub Security Advisories** on this repository rather than opening a public issue:

- https://github.com/D9theCoder/windows-gunk-decimator/security/advisories/new

Include reproduction steps (on synthetic paths only) and the `wgd --version` output.

## Code Signing Policy

Free code signing is provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/) (once enrolled and enabled via GitHub Actions).

- **Build Provenance:** All official release binaries are built exclusively from commits on the `main` branch of this public repository using GitHub-hosted `windows-latest` runners via [`.github/workflows/release.yml`](.github/workflows/release.yml). Every release also publishes a GitHub Build Provenance Attestation and a `SHA256SUMS.txt` digest.
- **Key Custody:** Private signing keys are managed inside SignPath's Hardware Security Module (HSM). Project maintainers do not have access to raw private key material.
- **Scope of Signed Artifacts:** Only the single first-party executable built from this repository (`wgd-x86_64-windows.exe`) is submitted for signing. Third-party binaries are not signed.
- **Team & Review Roles:**
  - **Committers / Reviewers:** Repository maintainers (`D9theCoder`).
  - **Approvers:** Release signing requests are triggered only by commits on the `main` branch that pass the automated test suite and `--audit-rules` Hard Blocklist check.
- **Privacy & Telemetry:** `wgd` does not collect telemetry and does not run background services. This program will not transfer any information to other networked systems unless specifically requested by the user, with one exception: when the window opens, it asks `api.github.com` for a new version, at most once a day. As with each web request, GitHub sees the IP address of the PC and the version of `wgd`. The user can turn this check off with **Help > Check Automatically Each Day**. The command line modes never use the network.
- **Updates:** `wgd` downloads a new version only after a click, only over HTTPS, and only from the GitHub release of this repository. It checks the SHA-256 digest of the release. The digest comes from the same release, so it does not prove the publisher.
- **DLL loading:** the Windows loader searches for the DLLs that `wgd` imports only in the Windows system folder, not in the folder of `wgd.exe`.
