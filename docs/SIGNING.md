# Code Signing and SmartScreen

`wgd` works without a signature. A signature adds a publisher name to the UAC prompt and lets Windows detect a changed file.

| Situation | Use | Cost |
| :--- | :--- | :--- |
| Public open-source releases (recommended) | [SignPath Foundation](#3-free-open-source-signing-signpath-foundation) + [GitHub Attestation](#6-verify-a-download) | Free |
| Personal use on your own PC | [Self-signed certificate](#1-self-signed-certificate-personal-use) | Free |
| Bring-your-own commercial CA certificate | [PFX signing in GitHub Actions](#4-sign-releases-with-a-pfx-certificate) | Paid |
| Download of a release | [Check SHA-256 + Attestation](#6-verify-a-download) | Free |

Use PowerShell 7 for the commands in this guide.

## 1. Self-signed certificate (personal use)

Create the certificate in your user store. The private key cannot be exported, so it stays on this PC.

```powershell
$cert = New-SelfSignedCertificate -Type CodeSigningCert `
  -Subject 'CN=wgd local signing' `
  -CertStoreLocation Cert:\CurrentUser\My `
  -KeyAlgorithm RSA -KeyLength 3072 -HashAlgorithm SHA256 `
  -KeyExportPolicy NonExportable `
  -NotAfter (Get-Date).AddYears(2)
$cert.Thumbprint
Export-Certificate -Cert $cert -FilePath .\wgd-local.cer
```

Trust the public part (`.cer`) in an **elevated** terminal. The machine store is necessary, because UAC does not use the certificates that only your user trusts.

```powershell
Import-Certificate .\wgd-local.cer -CertStoreLocation Cert:\LocalMachine\Root
Import-Certificate .\wgd-local.cer -CertStoreLocation Cert:\LocalMachine\TrustedPublisher
```

> **Warning:** This PC then trusts all programs that are signed with this key. Do not share the key, and do not ask other people to install the certificate.

After you sign `wgd.exe` (section 2), the UAC prompt of **Restart as Admin** shows `wgd local signing` instead of "Unknown publisher".

To remove the trust again, run this in an elevated terminal:

```powershell
Get-ChildItem Cert:\LocalMachine\Root, Cert:\LocalMachine\TrustedPublisher |
  Where-Object Subject -eq 'CN=wgd local signing' | Remove-Item
```

## 2. Sign with `signtool.exe`

`signtool.exe` is part of the Windows SDK. Sign after each build, because a new build has no signature.

```powershell
$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\signtool.exe" |
  Sort-Object { [version]$_.Directory.Parent.Name } -Descending |
  Select-Object -First 1 -ExpandProperty FullName

# Certificate in your user store
& $signtool sign /sha1 $cert.Thumbprint /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 .\target\release\wgd.exe

# Or: certificate in a .pfx file
& $signtool sign /f .\codesign.pfx /p '<password>' /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 .\target\release\wgd.exe

& $signtool verify /pa /v .\target\release\wgd.exe
```

- `/fd SHA256` sets the hash of the file.
- `/tr` and `/td SHA256` add an RFC 3161 timestamp. The signature then stays valid after the certificate expires.
- `verify /pa` fails if this PC does not trust the certificate.

## 3. Free open-source signing (SignPath Foundation)

[`release.yml`](../.github/workflows/release.yml) is pre-wired for **[SignPath Foundation](https://signpath.org/open-source)**, which provides free trusted Windows code signing for public MIT-licensed projects built on GitHub Actions. [`SECURITY.md`](../SECURITY.md) already includes the required Code Signing Policy.

1. Apply at `https://signpath.org/open-source` with this public repository URL (`https://github.com/D9theCoder/windows-gunk-decimator`).
2. After approval (typically 1–2 business days), link this GitHub repository as a Trusted Build System in SignPath and create project slug `windows-gunk-decimator` with signing policy `release-signing`.
3. Add the SignPath credentials to GitHub Actions (`Settings > Secrets and variables > Actions`):

```powershell
gh secret set SIGNPATH_API_TOKEN                                 # paste API token from SignPath
gh variable set SIGNPATH_ORGANIZATION_ID --body "<org-guid>"     # organization GUID from SignPath
```

Optional override variables if you use different slugs: `SIGNPATH_PROJECT_SLUG`, `SIGNPATH_POLICY_SLUG`, `SIGNPATH_ARTIFACT_SLUG`.

Once set, each push to `main` automatically builds, submits `wgd-x86_64-windows.exe` to SignPath, verifies the Authenticode signature, generates `SHA256SUMS.txt` and a GitHub Build Provenance Attestation, and publishes the signed release.

## 4. Sign releases with a `.pfx` certificate

If SignPath is not configured, [`release.yml`](../.github/workflows/release.yml) falls back to PFX signing when both secrets exist. If neither SignPath nor PFX secrets are set, the workflow skips Authenticode signing and publishes an unsigned binary with `SHA256SUMS.txt` and GitHub Build Provenance Attestation.

| Secret | Content |
| :--- | :--- |
| `CODESIGN_PFX_BASE64` | The `.pfx` file (certificate and private key) as Base64 text |
| `CODESIGN_PFX_PASSWORD` | The password of the `.pfx` file. It must not be empty. |

Set them with the GitHub CLI:

```powershell
[Convert]::ToBase64String([IO.File]::ReadAllBytes("$PWD\codesign.pfx")) | gh secret set CODESIGN_PFX_BASE64
gh secret set CODESIGN_PFX_PASSWORD   # asks for the value
```

Never commit a `.pfx` file. The workflow writes it to a temporary file and always deletes that file after signing.

**Which certificate works:**

- The certificate must chain to a CA that Windows trusts. The workflow runs `signtool verify /pa`, so a self-signed certificate **stops the release**.
- Since June 2023, public CAs must keep new code signing keys on certified hardware. Most CAs therefore do not supply a `.pfx` file for a new certificate.
- If you have no exportable certificate, use a cloud signing service, for example Azure Artifact Signing (formerly Trusted Signing) or SignPath. Replace the signing step in `release.yml` with the action of that service.

## 5. SmartScreen basics

- SmartScreen checks files that have the "Mark of the Web", which browsers add to downloads. A binary that you build on your own PC does not have this mark.
- The warning "Windows protected your PC" means that the file or the publisher has little reputation. It does not mean that malware was found.
- Reputation belongs to the file hash and to the signing certificate. An unsigned file starts again at zero with each release. A trusted signature lets reputation move to the next release.
- A new certificate also starts without reputation. This includes EV certificates, which no longer skip the warning.
- A self-signed certificate gives no SmartScreen reputation.

If the hash is correct (section 6), you can remove the mark:

```powershell
Unblock-File .\wgd-x86_64-windows.exe
```

## 6. Verify a download

Every public release includes `SHA256SUMS.txt` and a **GitHub Build Provenance Attestation** (cryptographically proving the binary was built by GitHub Actions from this exact repository).

Verify GitHub build provenance with the GitHub CLI:

```powershell
gh attestation verify .\wgd-x86_64-windows.exe --repo D9theCoder/windows-gunk-decimator
```

Verify the SHA-256 hash:

```powershell
$expected = (Get-Content .\SHA256SUMS.txt).Split(' ')[0]
$actual = (Get-FileHash .\wgd-x86_64-windows.exe -Algorithm SHA256).Hash
if ($actual -eq $expected) { 'OK' } else { 'MISMATCH: do not run this file' }
```

The hash detects a damaged or replaced download. It does not prove who made the file, because the hash comes from the same release page. The updater in `wgd` makes the same hash check, so it has the same limit. For a signed release, also check the publisher:

```powershell
Get-AuthenticodeSignature .\wgd-x86_64-windows.exe | Format-List Status, SignerCertificate, TimeStamperCertificate
```
