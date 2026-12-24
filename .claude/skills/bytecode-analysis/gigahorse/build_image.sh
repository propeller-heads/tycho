#!/usr/bin/env bash
# Builds the Gigahorse image that scripts/analyse.py runs.
#
# The image is built from the Gigahorse sources at a fixed commit with the Dockerfile of that
# commit, because the image published by the Gigahorse project predates the storage-modelling
# client libraries that gigahorse/analysis.dl includes. The commit is part of the image tag, and
# analyse.py records it in every list file.
#
# usage: build_image.sh

set -euo pipefail

REPOSITORY=https://github.com/nevillegrech/gigahorse-toolchain
COMMIT=1b06cef82f0a29790e87f576eba6d6d793170d70
IMAGE=tycho-gigahorse:1b06cef

sources=$(mktemp -d)
trap 'rm -rf "$sources"' EXIT

cd "$sources"

# A commit is fetched by hash, which `git clone` cannot do.
git init --quiet
git remote add origin "$REPOSITORY"
git fetch --quiet --depth 1 origin "$COMMIT"
git checkout --quiet FETCH_HEAD
# souffle-addon, the functor library the Datalog clients link against, is a submodule.
git submodule update --quiet --init --recursive --depth 1

docker build --tag "$IMAGE" --file docker/linux/Dockerfile .
echo "built $IMAGE from $REPOSITORY at $COMMIT"
