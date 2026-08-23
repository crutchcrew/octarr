#!/usr/bin/env bash
set -e

VERSION="${VERSION:-stable}"

USERNAME="${_REMOTE_USER:-}"
if [ -z "${USERNAME}" ] || [ "${USERNAME}" = "root" ]; then
    echo "claude-code feature: no non-root remote user detected, skipping native install." >&2
    exit 0
fi

USER_HOME="${_REMOTE_USER_HOME:-$(getent passwd "${USERNAME}" | cut -d: -f6)}"

if ! command -v curl >/dev/null 2>&1; then
    if command -v apt-get >/dev/null 2>&1; then
        apt-get update -y
        apt-get install -y --no-install-recommends curl ca-certificates
    elif command -v apk >/dev/null 2>&1; then
        apk add --no-cache curl ca-certificates
    fi
fi

echo "Installing Claude Code (${VERSION}) for user '${USERNAME}'..."
su - "${USERNAME}" -c "curl -fsSL https://claude.ai/install.sh | bash -s ${VERSION}"

# The native installer places the binary under ~/.local/bin. Symlink it onto
# /usr/local/bin, which is already on PATH for every shell (interactive,
# non-interactive, and login), instead of patching PATH ourselves.
if [ -x "${USER_HOME}/.local/bin/claude" ]; then
    ln -sf "${USER_HOME}/.local/bin/claude" /usr/local/bin/claude
fi
