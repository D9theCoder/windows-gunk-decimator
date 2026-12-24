#!/bin/bash
# gx-build: builds the checkout in the folder that setup prepared (GX), so only what changed is compiled.
# gx-ready (--ready): puts the installed packages into the checkout. --warm: builds GX as it is, for cloud-setup.sh.
set -o pipefail
GX="${GX:?run this as gx-build or gx-ready}"
say() { echo "== $* (${SECONDS}s)"; }
locks() { (cd "$1" && cat $LOCKFILES 2> /dev/null | sha256sum); }

if [ "$1" != --warm ]; then
  repo="$(git rev-parse --show-toplevel)" && cd "$repo" || exit 1
  . "$([ -f scripts/cloud-config.sh ] && echo . || echo "$GX")/scripts/cloud-config.sh"
  # Setup may have had no access to the cache, as with a private repository. The session has it.
  if [ -n "$CACHE_PATHS" ] && [ ! -e "$GX/.gx-cache" ]; then
    if fetch_cache "$repo"; then touch "$GX/.gx-cache"; else echo "No compiled cache: the first build will be slow"; fi
  fi
else
  . "$GX/scripts/cloud-config.sh"
fi

if [ "$1" = --ready ]; then
  same=1
  [ -n "$READY_PATHS" ] && [ "$(locks "$repo")" = "$(locks "$GX")" ] || same=
  for path in $READY_PATHS; do [ -e "$path" ] || [ -e "$GX/$path" ] || same=; done
  if [ -n "$same" ]; then
    for path in $READY_PATHS; do [ -e "$path" ] || { mkdir -p "$(dirname "$path")" && cp -a "$GX/$path" "$path"; } || exit 1; done
  else
    (packages) || exit 1
  fi
  say "The repository is ready"
  grep '^FAILED' /var/log/gx-setup.log
  exit 0
fi

exec 9> "$GX/.gx-lock"
flock -n 9 || { echo "Another build is running"; exit 1; }

if [ "$1" != --warm ]; then
  say "Copying what changed to $GX"
  list="$(mktemp)"
  # Tracked and new files, without ignored ones and those deleted here.
  git ls-files -z -co --exclude-standard | while IFS= read -r -d '' file; do
    if [ -e "$file" ] || [ -L "$file" ]; then printf '%s\0' "$file"; fi
  done | LC_ALL=C sort -zu > "$list"
  [ -f "$GX/.gx-files" ] || git -C "$GX" ls-files -z | LC_ALL=C sort -zu > "$GX/.gx-files"
  # Files of the last copy that are gone from the checkout.
  LC_ALL=C comm -z -13 "$list" "$GX/.gx-files" | (cd "$GX" && xargs -0r rm -f --)
  # Compares contents, so an unchanged file keeps its time and isn't compiled again.
  rsync -lpc --from0 --files-from="$list" ./ "$GX/" || exit 1
  mv "$list" "$GX/.gx-files"
fi

cd "$GX" || exit 1
if [ "$1" = --warm ]; then
  locks . > .gx-packages
elif [ "$(cat .gx-packages 2> /dev/null)" != "$(locks .)" ]; then
  say "Installing packages"
  (packages) || exit 1
  locks . > .gx-packages
fi

say "Building"
(build) 9>&- || { say "The build failed"; exit 1; }
if [ "$1" != --warm ]; then
  for path in $RESULTS; do
    git -C "$repo" check-ignore -q "$path" || { echo "$path is not git-ignored, so it stays in $GX"; continue; }
    rm -rf "${repo:?}/$path" && mkdir -p "$(dirname "$repo/$path")" && cp -a "$path" "$repo/$path" || exit 1
  done
  cd "$repo" || exit 1
fi
say "Checking the result"
(check) || { say "The check failed"; exit 1; }
say "Done"
