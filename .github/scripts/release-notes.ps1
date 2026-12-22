# Prints Markdown release notes from the commit subjects since the last release tag.
param([Parameter(Mandatory)][string]$Version, [Parameter(Mandatory)][string]$Repository)
$ErrorActionPreference = 'Stop'

$url = "https://github.com/$Repository"
$last = git describe --tags --abbrev=0 --match 'v[0-9]*' HEAD 2>$null
$range = if ($last) { "$last..HEAD" } else { 'HEAD' }
$commits = git log --no-merges --reverse --format='%h%x09%s' $range
if ($LASTEXITCODE -ne 0) { throw "git log exited with $LASTEXITCODE" }

$groups = [ordered]@{ 'New features' = @(); 'Fixes' = @(); 'Other changes' = @() }
foreach ($commit in $commits) {
  $hash, $subject = $commit -split "`t", 2
  if ($subject -cmatch '^chore(\([^)]*\))?: bump the version') { continue }
  $group = 'Other changes'
  $breaking = ''
  if ($subject -cmatch '^(?<type>[a-z]+)(\([^)]*\))?(?<mark>!)?: (?<text>.+)$') {
    if ($Matches.type -eq 'feat') { $group = 'New features' }
    if ($Matches.type -eq 'fix') { $group = 'Fixes' }
    if ($Matches.mark) { $breaking = '**Breaking:** ' }
    $subject = $Matches.text
  }
  $subject = $subject.Substring(0, 1).ToUpperInvariant() + $subject.Substring(1)
  # The invisible space stops GitHub from notifying a user with that name.
  $subject = $subject.Replace('<', '&lt;').Replace('@', "@$([char]0x200B)")
  $groups[$group] += "- $breaking$subject ([$hash]($url/commit/$hash))"
}

foreach ($title in $groups.Keys) {
  if ($groups[$title]) { "## $title", '', $groups[$title], '' }
}
'## Install', ''
'Download `wgd-x86_64-windows.exe` and start it. With [Scoop](https://scoop.sh):', ''
'```powershell', "scoop install $url/releases/latest/download/wgd.json", '```'
if ($last) { '', "**All changes:** [$last...v$Version]($url/compare/$last...v$Version)" }
