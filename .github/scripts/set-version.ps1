# Writes the release version into the checkout of the build. The change is not committed.
param([Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version)
$ErrorActionPreference = 'Stop'

$edits = @(
  @('Cargo.toml', '(?m)^(version = ")[^"]+', "`${1}$Version"),
  @('Cargo.lock', '(name = "windows-gunk-decimator"\r?\nversion = ")[^"]+', "`${1}$Version"),
  @('app.manifest', '(<assemblyIdentity\s+version=")[^"]+', "`${1}$Version.0")
)
foreach ($edit in $edits) {
  $file, $pattern, $replacement = $edit
  $text = [IO.File]::ReadAllText("$PWD/$file")
  $regex = [regex]$pattern
  if (-not $regex.IsMatch($text)) { throw "No version found in $file" }
  [IO.File]::WriteAllText("$PWD/$file", $regex.Replace($text, $replacement, 1))
}
