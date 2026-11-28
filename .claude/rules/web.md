---
paths:
  - "SovEmu.Web/**"
---

# SovEmu.Web: a frozen copy

The web client moved to its own repository,
[sovereign-media/SovEmu.Web](https://github.com/sovereign-media/SovEmu.Web), with its history,
its CI, its releases and its rules (architecture, React style, tests, its side of the contracts).
Make every web change there, in a pull request of its own.

`SovEmu.Web/` here is the copy the image still builds, frozen at the split (sovereign-media/SovEmu
09de789). CI and the pre-push hook refuse a change to it. Phase 2 of #308 replaces it: the image
takes the web repository's released bundle (`bleeding` for a bleeding build, the version
`versions.json` pins for a release), and `SovEmu.Web` becomes an unpinned submodule at this path,
as `SovEmu.Android`, `SovEmu.iOS` and `SovEmu.Docs` are.

A server change the shipped web client cannot take (a field it reads removed or renamed) fails
this copy's build in CI. Change the web client first, in its repository.
