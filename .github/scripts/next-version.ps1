# Prints the version of the next release, or nothing if HEAD already has a release tag.
#
# The commits since the last tag decide the step: a breaking change or `feat` raises the minor
# version, everything else the patch version. From 1.0.0 on, a breaking change raises the major
# version. A higher version in Cargo.toml always wins, so a version can also be chosen by hand.
$ErrorActionPreference = 'Stop'

function Invoke-Git {
  $output = git @args
  if ($LASTEXITCODE -ne 0) { throw "git $args exited with $LASTEXITCODE" }
  $output
}

$pattern = '^v(\d+\.\d+\.\d+)$'
if (Invoke-Git tag --points-at HEAD | Where-Object { $_ -match $pattern }) { return }

$last = Invoke-Git tag --merged HEAD |
  ForEach-Object { if ($_ -match $pattern) { [version]$Matches[1] } } |
  Sort-Object | Select-Object -Last 1
$manifest = [version]([regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(\d+\.\d+\.\d+)"').Groups[1].Value)
if (-not $last) { return "$manifest" }

$log = (Invoke-Git log --format=%B%x00 "v$last..HEAD") -join "`n"
$messages = $log -split "`0" | ForEach-Object Trim | Where-Object { $_ }
$breaking = $messages | Where-Object { $_ -cmatch '^\w+(\([^)]*\))?!:' -or $_ -cmatch '(?m)^BREAKING[ -]CHANGE:' }
$feature = $messages | Where-Object { $_ -cmatch '^feat(\([^)]*\))?:' }

$next = if ($breaking -and $last.Major -ge 1) {
  [version]::new($last.Major + 1, 0, 0)
} elseif ($breaking -or $feature) {
  [version]::new($last.Major, $last.Minor + 1, 0)
} else {
  [version]::new($last.Major, $last.Minor, $last.Build + 1)
}
"$(if ($manifest -gt $next) { $manifest } else { $next })"
