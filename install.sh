#!/bin/sh
set -eu

fail() {
    printf 'kube-commander: %s\n' "$*" >&2
    exit 1
}

for tool in curl uname mktemp mkdir chmod mv rm; do
    command -v "$tool" >/dev/null 2>&1 || fail "Required command not found: $tool"
done

os=$(uname -s)
arch=$(uname -m)
case "$os" in
    Darwin|Linux) ;;
    *) fail "Unsupported operating system: $os. Supported systems: macOS and Linux." ;;
esac
case "$arch" in
    arm64|aarch64)
        if [ "$os" = Darwin ]; then arch=arm64; else arch=aarch64; fi
        ;;
    x86_64|amd64) arch=x86_64 ;;
    *) fail "Unsupported architecture: $arch. Supported architectures: ARM64 and x86_64." ;;
esac

version=${KUBE_COMMANDER_VERSION-latest}
case "$version" in
    ''|.|..|*[!A-Za-z0-9._-]*) fail "Invalid KUBE_COMMANDER_VERSION: use a release tag such as v0.1.0, or latest." ;;
esac
if [ "${KUBE_COMMANDER_INSTALL_DIR+x}" = x ]; then
    install_dir=$KUBE_COMMANDER_INSTALL_DIR
else
    [ -n "${HOME:-}" ] || fail "HOME is unset; set KUBE_COMMANDER_INSTALL_DIR explicitly."
    install_dir=$HOME/.local/bin
fi
[ -n "$install_dir" ] || fail "KUBE_COMMANDER_INSTALL_DIR must not be empty."
case "$install_dir" in
    /*|./*|../*) ;;
    *) install_dir=./$install_dir ;;
esac

asset=kube-commander-$os-$arch
base=https://github.com/asancheza/kube-commander/releases
if [ "$version" = latest ]; then
    url=$base/latest/download/$asset
else
    url=$base/download/$version/$asset
fi
destination=$install_dir/kube-commander
[ ! -d "$destination" ] || fail "Installation target is a directory: $destination"
mkdir -p "$install_dir" || fail "Cannot create $install_dir. Choose a writable KUBE_COMMANDER_INSTALL_DIR."

# Keep the download on the destination filesystem for an atomic replacement.
download=$(mktemp "$install_dir/.kube-commander.XXXXXX") || fail "Cannot write to $install_dir."
trap 'rm -f "$download"' 0
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

printf 'Downloading %s (%s)...\n' "$asset" "$version"
if ! curl --fail --location --silent --show-error \
    --proto '=https' --proto-redir '=https' \
    --connect-timeout 10 --max-time 300 --retry 2 \
    --output "$download" "$url"; then
    fail "Download failed. This release may not include $os/$arch. Available binaries: $base"
fi
[ -s "$download" ] || fail "Downloaded an empty binary; the existing installation was not changed."
chmod 755 "$download"
[ ! -d "$destination" ] || fail "Installation target became a directory: $destination"
mv -f "$download" "$destination"

printf 'Installed kube-commander to %s\n' "$destination"
case ":${PATH:-}:" in
    *":$install_dir:"*) ;;
    *) printf 'Add %s to PATH, or run %s directly.\n' "$install_dir" "$destination" ;;
esac
if ! command -v kubectl >/dev/null 2>&1; then
    printf 'Note: kubectl is required for live clusters; --demo works without it.\n'
fi
