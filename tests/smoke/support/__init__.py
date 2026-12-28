"""Shared setup for the installation smoke tests."""

if not __debug__:
    raise SystemExit("Smoke tests require assertions. Remove -O and unset PYTHONOPTIMIZE.")
