# Fills the Scoop and WinGet templates with the version and the hash of the released file.
param(
  [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
  [Parameter(Mandatory)][string]$Binary,
  [Parameter(Mandatory)][string]$OutDir
)
$ErrorActionPreference = 'Stop'

$hash = (Get-FileHash $Binary -Algorithm SHA256).Hash.ToLowerInvariant()
foreach ($template in 'packaging/scoop/wgd.json', 'packaging/winget/D9theCoder.wgd.yaml') {
  $text = (Get-Content $template -Raw).Replace('{{VERSION}}', $Version).Replace('{{SHA256}}', $hash)
  if ($text.Contains('{{')) { throw "$template has an unknown placeholder" }
  if (-not ($text.Contains($hash) -and $text.Contains("/v$Version/"))) { throw "$template has no version or hash" }
  if ($template.EndsWith('.json')) { $null = $text | ConvertFrom-Json }
  Set-Content (Join-Path $OutDir (Split-Path $template -Leaf)) $text -NoNewline
}
