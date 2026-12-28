#!/usr/bin/env bash
# Builds the Gigahorse image that scripts/analyse.py runs.
#
# The image is built from the Gigahorse sources at a fixed commit with the Dockerfile of that
# commit, because the image published by the Gigahorse project predates the storage-modelling
# client libraries that gigahorse/rules/analysis.dl includes. shared_code.patch corrects the
# decompiler where code that several places share jumps back to each of them: without it, values of
# one stack position show up in another. The commit and the patch are part of the image tag, and
# analyse.py records them in every list file. The Dockerfile next to this script adds Gigahorse's own
# Datalog programs in compiled form, so that analyse.py compiles only gigahorse/rules/analysis.dl.
#
# usage: build_image.sh

set -euo pipefail

REPOSITORY=https://github.com/nevillegrech/gigahorse-toolchain
COMMIT=e5a3a26a13bb6684bf66dad68a78546bbd623473

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
patch=$here/shared_code.patch
patch_hash=$(sha256sum "$patch")
IMAGE=tycho-gigahorse:${COMMIT:0:7}-${patch_hash:0:7}
sources=$(mktemp -d)
trap 'rm -rf "$sources"' EXIT

# souffle-addon, the functor library the Datalog clients link against, is a submodule.
# `--revision` needs git 2.49.
git clone --quiet --depth 1 --revision "$COMMIT" --recurse-submodules --shallow-submodules \
  "$REPOSITORY" "$sources"
git -C "$sources" apply "$patch"

docker build --tag "$IMAGE-base" --file "$sources/docker/linux/Dockerfile" "$sources"
docker build --tag "$IMAGE" --build-arg BASE="$IMAGE-base" "$here"
echo "built $IMAGE from $REPOSITORY at $COMMIT with $(basename "$patch")"
