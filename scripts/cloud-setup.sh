#!/bin/bash
# Prepares a Claude Code cloud session. The environment's Setup script box gets the repository into /opt/gx/repo and runs this.
# It has to end within about 5 minutes, or its snapshot isn't kept. A part that fails is logged and never stops the session.
export GX="$(cd "$(dirname "$0")/.." && pwd)"
exec > /var/log/gx-setup.log 2>&1
export DEBIAN_FRONTEND=noninteractive
LIMIT="${GX_LIMIT:-265}"
mkdir -p "$HOME/.claude"
rm -f /tmp/gx-done-* "$GX/.gx-cache"
. "$GX/scripts/cloud-config.sh"

run_tools() { apt-get update -qq; tools && touch /tmp/gx-done-tools; }
run_packages() {
  # Packages may need a tool that tools() installs. Take this line out if they don't: both then run side by side.
  until [ -e /tmp/gx-done-tools ]; do sleep 1; done
  cd "$GX" && packages && touch /tmp/gx-done-packages
}
run_cache() { fetch_cache "$GX" && touch "$GX/.gx-cache"; }
run_build() {
  until [ -e /tmp/gx-done-tools ] && [ -e /tmp/gx-done-packages ] && [ -e /tmp/gx-done-cache ]; do sleep 1; done
  bash "$GX/scripts/cloud-build.sh" --warm > /var/log/gx-build.log 2>&1
}
part() {
  if timeout $((LIMIT - SECONDS)) bash -c '. "$GX/scripts/cloud-config.sh"; '"$1"; then echo "OK $1 at ${SECONDS}s"; else echo "FAILED $1 at ${SECONDS}s"; fi
}

cat > /usr/local/bin/gx-ready <<READY
#!/bin/bash
export GX="$GX"
exec bash "$GX/scripts/cloud-build.sh" --ready
READY
cat > /usr/local/bin/gx-build <<BUILD
#!/bin/bash
export GX="$GX"
script="\$(git rev-parse --show-toplevel)/scripts/cloud-build.sh"
[ -f "\$script" ] || script="$GX/scripts/cloud-build.sh"
exec bash "\$script" "\$@"
BUILD
chmod +x /usr/local/bin/gx-ready /usr/local/bin/gx-build

grep -qs gx-ready "$HOME/.claude/CLAUDE.md" || cat >> "$HOME/.claude/CLAUDE.md" <<NOTE

In the ${REPO#*/} repo, run \`gx-ready\` first instead of installing packages. It prints any setup part that failed; details are in /var/log/gx-setup.log.
To check and build, run \`gx-build\`: format check, Clippy for the MSVC target, test build and release build. It goes on from a build that setup started, and copies the .exe into the checkout ($RESULTS).
wgd is a Windows program on a Linux machine. \`cargo test --target x86_64-pc-windows-gnu\` runs the tests under Wine, where some Windows tests fail. Compare with the failures on an unchanged checkout; CI on Windows is the real test.
NOTE

export -f run_tools run_packages run_cache run_build
part run_tools &
part run_packages &
{
  # The build waits for the cache, and goes on without it after a minute.
  if [ -n "$CACHE_PATHS" ] && [ "${GX_CACHE:-1}" != 0 ]; then LIMIT=$((SECONDS + 60)) part run_cache; fi
  touch /tmp/gx-done-cache
} &
timeout $((LIMIT - SECONDS)) bash -c run_build   # being stopped here is normal for a long build
stop_build
echo "Build at ${SECONDS}s: $(grep '^== Done' /var/log/gx-build.log || echo 'not finished, gx-build goes on from here')"
wait
echo "Setup ended at ${SECONDS}s"
exit 0
