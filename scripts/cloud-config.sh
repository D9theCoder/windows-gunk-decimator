# What cloud sessions need to know about this project. Read by cloud-setup.sh and cloud-build.sh.
# The functions run in the root of a copy of the repository.
# wgd is a Windows program and cloud sessions run Linux: Clippy checks the MSVC target, and MinGW builds
# the .exe and the tests. CI on Windows stays the real test.
REPO=D9theCoder/windows-gunk-decimator
LOCKFILES="Cargo.lock"
READY_PATHS=""                    # crates are in ~/.cargo, outside the project
RESULTS="target/x86_64-pc-windows-gnu/release/wgd.exe"
CACHE_PATHS=""                    # a clean build is short, so there is no compiled cache
export PATH="$HOME/.cargo/bin:$PATH"

tools() {
  apt-get install -y -qq --no-install-recommends rsync gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64 wine64 || return 1
  # CI uses the latest stable Rust, so the session does too.
  rustup toolchain install stable --no-self-update --profile minimal -c clippy,rustfmt \
    -t x86_64-pc-windows-msvc,x86_64-pc-windows-gnu || return 1
  # Wine 9 crashes with some of a session's environment variables, so it starts with a clean environment.
  cat > /usr/local/bin/gx-wine <<'WINE'
#!/bin/sh
exec env -i HOME="$HOME" PATH=/usr/bin:/bin LANG=C.UTF-8 WINEDEBUG=-all WINEDLLOVERRIDES="mscoree,mshtml=" \
  RUST_BACKTRACE="${RUST_BACKTRACE:-0}" /usr/lib/wine/wine64 "$@"
WINE
  chmod +x /usr/local/bin/gx-wine
  grep -qs gx-wine "$HOME/.cargo/config.toml" ||
    printf '\n[target.x86_64-pc-windows-gnu]\nrunner = "/usr/local/bin/gx-wine"\n' >> "$HOME/.cargo/config.toml"
}
packages() { cargo fetch --locked; }
build() {
  cargo fmt --check &&
    cargo clippy --locked --all-targets --target x86_64-pc-windows-msvc -- -D warnings &&
    cargo test --locked --target x86_64-pc-windows-gnu --no-run &&
    cargo build --locked --release --target x86_64-pc-windows-gnu
}
# The same size limit as CI. The MinGW .exe is not the one that ships.
check() { [ "$(stat -c %s target/x86_64-pc-windows-gnu/release/wgd.exe)" -lt 5242880 ]; }
stop_build() { :; }

# Nothing below needs changing.
# Downloads the compiled cache with the access that the repository in folder $1 has.
fetch_cache() {
  local store part ok=1
  store="$(mktemp -d)"
  # Kept out of the repository's own objects, so nothing of it stays behind.
  export GIT_ALTERNATE_OBJECT_DIRECTORIES="$(git -C "$1" rev-parse --path-format=absolute --git-path objects)"
  if GIT_TERMINAL_PROMPT=0 GIT_OBJECT_DIRECTORY="$store" git -C "$1" fetch -q --no-tags origin refs/gx/cloud-cache; then
    (
      set -o pipefail
      export GIT_OBJECT_DIRECTORY="$store"
      for part in $(git -C "$1" ls-tree --name-only FETCH_HEAD); do git -C "$1" cat-file blob "FETCH_HEAD:$part" || exit 1; done |
        tar -C "$HOME" -xz
    ) && ok=0
  fi
  unset GIT_ALTERNATE_OBJECT_DIRECTORIES
  rm -rf "$store"
  return $ok
}
