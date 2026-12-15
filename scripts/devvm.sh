#!/usr/bin/env bash
# The persistent ARM64 development VM: build, start, stop, status, ssh, provision.
# See docs/dev-vm.md.
exec python3 "$(cd "$(dirname "$0")" && pwd)/devvm.py" "$@"
