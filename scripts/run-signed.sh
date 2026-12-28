#!/usr/bin/env bash
# Cargo runner (see .cargo/config.toml): signs the program ad hoc with the
# hypervisor entitlement, which Hypervisor.framework requires, then runs it.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
codesign --sign - --entitlements "$root/packaging/cardbox_arm.entitlements" --force "$1" 2>/dev/null
exec "$@"
