#!/usr/bin/env bash
#
# Publishes an image already pushed to GHCR under more tags, as an OCI index that carries the
# image's OCI labels as index annotations. CI's publish steps (ci.yml) all end here.
#
#   scripts/publish-image.sh ghcr.io/sovereign-media/sovemu:sha-<commit> bleeding bleeding-<stamp>
#
# The first argument is the pushed image (a tag or a digest); the rest are the tags to publish it
# under, in the same repository, and may include the source's own tag. The index is made by digest,
# so it wraps exactly the image that was tested, and nothing is rebuilt.
#
# Why an annotated index: GHCR's package page takes its description (and its source and licence)
# from the `org.opencontainers.image.*` annotations of the index a tag points at, never from the
# labels in the image's config. `docker buildx imagetools create` makes an index even from a
# single-platform image, and one with no annotations shows no description. So every tag goes
# through here, the source's own included, and the labels the Dockerfile sets are copied onto the
# index: the two cannot disagree. It fails unless the published index's description is the image's.

set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "usage: $0 <image ref> <tag>..." >&2
  exit 2
fi

src="$1"
shift
case "$src" in
  *@sha256:*) repo="${src%@*}" ;;
  *) repo="${src%:*}" ;;
esac

# By digest, so a tag moved meanwhile (or the source's own tag, rewritten below) cannot change what
# is published.
digest="$(docker buildx imagetools inspect "$src" --format '{{json .Manifest}}' | jq -r .digest)"
labels="$(docker buildx imagetools inspect "$repo@$digest" --format '{{json .Image.Config.Labels}}')"

args=()
while IFS= read -r annotation; do
  args+=(--annotation "index:$annotation")
done < <(jq -r 'to_entries[] | select(.key | startswith("org.opencontainers.image.")) | "\(.key)=\(.value)"' <<< "$labels")
if [ "${#args[@]}" -eq 0 ]; then
  echo "::error::$src has no org.opencontainers.image.* labels to annotate its index with"
  exit 1
fi
for tag in "$@"; do
  args+=(-t "$repo:$tag")
done

docker buildx imagetools create "${args[@]}" "$repo@$digest"

description="$(docker buildx imagetools inspect --raw "$repo:$1" \
  | jq -r '.annotations["org.opencontainers.image.description"] // empty')"
want="$(jq -r '.["org.opencontainers.image.description"] // empty' <<< "$labels")"
if [ -z "$description" ] || [ "$description" != "$want" ]; then
  echo "::error::$repo:$1's index has the description '$description', not the image's '$want': GHCR's page shows the index's"
  exit 1
fi
echo "Published $repo@$digest as: $*"
