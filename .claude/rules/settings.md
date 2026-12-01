---
paths:
  - "SovEmu.Backend/SovEmu.Server/src/main.rs"
  - "SovEmu.Backend/SovEmu.Server/src/structured.rs"
  - "SovEmu.Backend/SovEmu.Server/src/settings.rs"
  - "SovEmu.Backend/SovEmu.Server/src/configuration.rs"
  - "SovEmu.Backend/SovEmu.Server/src/graphql/settings.rs"
  - ".env.example"
  - "compose*.yaml"
---

# Settings: every setting is an environment variable

Nothing needs click-ops.

- **A new setting is a `SovEmu__<Area>__<Name>` variable on `Config`** (`main.rs`): PascalCase
  levels joined by `__`, as .NET and Sovereign name theirs, read in any letter case. It also gets
  a row in the README's table, a line in `.env.example`, a group and a **tier** in
  `configuration.rs` (setup, preference, tuning, housekeeping or internal: how likely an admin is
  to set it), and a fresh `SovEmu.Server/server-settings.csv`
  (`UPDATE_SETTINGS=1 cargo test -p sovemu-server server_settings_file`), copied to SovEmu.Docs
  `public/server-settings.csv`. The docs' Settings Reference shows only the setup tier.
- **A setting with a measured default per system is set per system only**
  (`SovEmu__Systems__<id>__…`): a server-wide one would replace every system's default at once.
- **Lists and maps use the `__` hierarchy**: one entry per index (`SovEmu__Users__0__Username`,
  `__1`), maps by key (`SovEmu__Systems__psx__Options__<name>`), parsed in `structured.rs` and
  gathered by `environment_changes` in `main.rs`.
- **Secrets come from the environment like any other setting** (Docker or Kubernetes secrets, no
  `_FILE` files) and join `SECRETS` in `main.rs`, so the startup log and the Configuration page
  redact them.
- **Anything an admin can do in the UI also happens on its own from configuration**: accounts,
  rescans, mirror syncs, metadata lookups, per-system cores and options. UI buttons are shortcuts,
  never the only way.
- **Where the UI stores a setting** (emulator settings, `system_settings`), the environment still
  wins: the UI shows it locked, and the page offers the stored values as environment lines.
- **Tunables are settings, not constants.** One deliberate exception: remote play (the STUN
  servers and the built-in TURN relay: its port, credentials and capacity) has no settings, so
  there is nothing to misconfigure. Don't add any; change the constants in `relay.rs` and
  `STUN_SERVERS` in `main.rs`. Its one switch is `SovEmu__Network__PortMapping` (on), because
  asking the router to forward ports changes another device, which some networks forbid; the
  port mapper's timings stay constants (`SovEmu.PortMapping`).
- A setting that needs more than a variable (a secret, a volume, a port) also needs the cluster's
  Helm chart, kept outside this repository, to provide it.
