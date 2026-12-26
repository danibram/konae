#!/bin/sh
set -eu

sed '/^\[workspace\.package\]$/,/^\[/s/^version = .*/version = "0.0.0"/' Cargo.toml > /deps/Cargo.toml
sed -E '/^name = "(kernel|konae|konae-backup|konae-processing)"$/ {
  n
  s/^version = .*/version = "0.0.0"/
}' Cargo.lock > /deps/Cargo.lock
