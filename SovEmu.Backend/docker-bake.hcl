# CI's container build (.github/workflows/ci.yml): the test suite and the shipped image in one
# BuildKit session, so their compiles run side by side. Run from the repository root:
#
#   docker buildx bake -f SovEmu.Backend/docker-bake.hcl ci
#
# Locally, `docker build` and `docker compose build` work as before.

group "ci" {
  targets = ["test", "image"]
}

# The same, and the dependency layers exported to BuildKit's GitHub cache: main runs this when the
# cache for its lockfile, manifests and Dockerfile is missing (ci.yml). Every other build reads them.
group "ci-deps" {
  targets = ["test", "image", "deps-release", "deps-test"]
}

# The dependencies alone (Dockerfile `deps-release`, `deps-test`: cargo-chef from the recipe). Only
# these are exported in full (`mode=max`): the layers after them hold SovEmu's own crates, which
# change with every commit, and exporting them each run cost as much as it saved (#245).
target "deps-release" {
  inherits = ["_common"]
  target   = "deps-release"
  output   = ["type=cacheonly"]
  cache-to = ["type=gha,scope=deps-release,mode=max"]
}

target "deps-test" {
  inherits = ["_common"]
  target   = "deps-test"
  output   = ["type=cacheonly"]
  cache-to = ["type=gha,scope=deps-test,mode=max"]
}

target "_common" {
  context    = "."
  dockerfile = "SovEmu.Backend/Dockerfile"
  platforms  = ["linux/amd64"]
}

# SovEmu's ScreenScraper developer credentials, as BuildKit secrets from the environment
# (ci.yml sets them from the repository's secrets; unset, none are built in). Both `test` and
# `image` pass them: the test suite waits on the same `build` stage the image ships, and BuildKit
# runs that compile once only while the two targets ask for it identically.
variable "SCREENSCRAPER_SECRETS" {
  default = [
    "id=screenscraper_devid,env=SOVEMU_BUILD_SCREENSCRAPER_DEVID",
    "id=screenscraper_devpassword,env=SOVEMU_BUILD_SCREENSCRAPER_DEVPASSWORD",
  ]
}

# The whole test suite inside the image's Debian (Mesa's llvmpipe for the GPU tests). Nothing
# is kept: its dependencies come from `deps-test`'s cache, the rest changes with every commit.
target "test" {
  inherits   = ["_common"]
  target     = "test"
  secret     = SCREENSCRAPER_SECRETS
  output     = ["type=cacheonly"]
  cache-from = ["type=gha,scope=deps-test", "type=gha,scope=deps-release"]
}

# Set by GitHub Actions; empty in a local bake.
variable "GITHUB_SHA" {
  default = ""
}

# The commit's time (ISO 8601, UTC), set by ci.yml; empty in a local bake.
variable "SOVEMU_BUILT" {
  default = ""
}

# The version CI publishes the image as (`0.1.0-bleeding.<UTC stamp>`, `0.1.0-rc.1`, `0.1.0`): the
# image's OCI version label. Empty in a local bake.
variable "SOVEMU_VERSION" {
  default = ""
}

# The web client's release in ./.web (`v0.1.0`, `bleeding@<commit>`), which scripts/fetch-web.sh
# reports and ci.yml passes; empty in a local bake.
variable "SOVEMU_WEB_RELEASE" {
  default = ""
}

# The shipped image (every core probed while building it), loaded for the smoke test and, on
# main, published to GHCR as it is (ci.yml).
target "image" {
  inherits   = ["_common"]
  target     = "runtime"
  tags       = ["sovemu:ci"]
  # The commit, its time and the web client's release, written beside sovemu-server for the admin
  # About page; with the version, they are also the image's OCI labels (the Dockerfile's LABEL,
  # which holds the fixed ones too). Only the runtime stage reads them, after the compile, which
  # therefore stays the same as `test`'s.
  args = {
    SOVEMU_REVISION    = GITHUB_SHA
    SOVEMU_BUILT       = SOVEMU_BUILT
    SOVEMU_VERSION     = SOVEMU_VERSION
    SOVEMU_WEB_RELEASE = SOVEMU_WEB_RELEASE
  }
  secret = SCREENSCRAPER_SECRETS
  output     = ["type=docker"]
  # Every stage it builds (the web client, the cores, the runtime's packages): `build` leaves only
  # the two binaries in its layer, so this exports no compiled crates.
  cache-from = ["type=gha,scope=image", "type=gha,scope=deps-release"]
  cache-to   = ["type=gha,scope=image,mode=max"]
}

# The test suite's line coverage (Dockerfile `coverage`): the reports, written to ./coverage
# (`summary.txt`, `lcov.info`, `html/`). CI's Coverage job runs it on main; locally,
# scripts/coverage.sh is quicker.
target "coverage" {
  inherits   = ["_common"]
  target     = "coverage"
  output     = ["type=local,dest=coverage"]
  cache-from = ["type=gha,scope=coverage", "type=gha,scope=deps-test"]
  cache-to   = ["type=gha,scope=coverage,mode=max"]
}
