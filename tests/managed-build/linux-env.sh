#!/bin/sh

engine=${KONAE_TEST_ENGINE:-docker}
builder=docker.io/library/rust@sha256:8e45ae5b178fa788bbbd818b42a1f93a6e2c03e7144badd5e0a37087537177e1
bun=docker.io/oven/bun@sha256:f2c7aa5140ac20d7977b569dd618d8a63338b092164a6e7732d03cf626cfac29
version=$(jq -er .version "$(dirname "$0")/../../package.json")
runtime=ghcr.io/danibram/konae:$version

container_run() {
  "$engine" run --platform linux/arm64 --label "konae.managed=${KONAE_TEST_RUN:-manual}" "$@"
}
