#!/usr/bin/env sh
set -eu

# Print the first non-loopback IPv4 address.
if command -v ip >/dev/null 2>&1; then
  ip -4 addr show scope global | awk '/inet /{print $2}' | cut -d/ -f1 | head -n1
  exit 0
fi

if command -v ifconfig >/dev/null 2>&1; then
  ifconfig | awk '/inet / && $2 != "127.0.0.1" {print $2; exit}'
  exit 0
fi

echo "Unable to determine IP address: neither ip nor ifconfig found" >&2
exit 1
