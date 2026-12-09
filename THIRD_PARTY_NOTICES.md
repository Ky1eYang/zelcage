# Third-Party Notices and License Disclosures

`zelcage` itself is dual-licensed under the **MIT License** ([LICENSE-MIT](LICENSE-MIT)) and the **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE)).

When distributing compiled `zelcage` binaries (including the bundled `zelcage-gateway` binary with embedded `zellij-bridge-plugin.wasm`, `zelcage-sandbox-init`, and `web/dist`), the following upstream third-party components carry specific license disclosure or attribution requirements.

---

## 1. Weak Copyleft (MPL-2.0) — Included in `zellij-bridge-plugin.wasm`

The following unmodified crates are licensed under the **Mozilla Public License 2.0 (MPL-2.0)** and are pulled in transitively via `zellij-tile` (`zellij-utils`) into the `wasm32-wasip1` plugin artifact (`zellij-bridge-plugin.wasm`).

Under MPL-2.0 §3.1 and §3.2, `zelcage` may be combined with these unmodified crates under `MIT OR Apache-2.0`, provided that recipients are informed of how to obtain the Source Code Form of the MPL-2.0 covered files:

| Component | Version | License | Dependency Path | Upstream Source |
| --- | --- | --- | --- | --- |
| `colored` | 3.1.1 | MPL-2.0 | `zellij-tile` → `zellij-utils` → `colored` | https://github.com/colored-rs/colored |
| `option-ext` | 0.2.0 | MPL-2.0 | `zellij-tile` → `zellij-utils` → `directories`/`dirs` → `dirs-sys` → `option-ext` | https://github.com/soc/option-ext |

Full MPL-2.0 text: https://www.mozilla.org/en-US/MPL/2.0/

---

## 2. Dual-Licensed Upstreams with Copyleft Options (Permissive Branch Elected)

The following transitive Rust dependencies offer a choice of licenses including a copyleft option. `zelcage` elects the permissive license branch in each case:

| Component | Version | Upstream License Expression | Elected License |
| --- | --- | --- | --- |
| `r-efi` | 5.3.0 / 6.0.0 | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | `MIT` / `Apache-2.0` |
| `self_cell` | 1.3.0 | `Apache-2.0 OR GPL-2.0-only` | `Apache-2.0` |

---

## 3. Permissive Crates & Frontend Packages Requiring Attribution

### Frontend (`web/dist`, bundled into `zelcage-gateway`)

All runtime frontend dependencies are permissively licensed under **MIT** or **Apache-2.0**:

| Package | License | Upstream |
| --- | --- | --- |
| `asciinema-player` | Apache-2.0 | https://github.com/asciinema/asciinema-player |
| `@xterm/xterm`, `@xterm/addon-fit`, `@xterm/addon-web-links`, `@xterm/addon-webgl` | MIT | https://github.com/xtermjs/xterm.js |
| `react`, `react-dom` | MIT | https://github.com/facebook/react |
| `react-router` | MIT | https://github.com/remix-run/react-router |
| `@tanstack/react-query` | MIT | https://github.com/TanStack/query |

### Rust Crates

All remaining runtime Rust dependencies are licensed under permissive licenses (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `Unicode-3.0`, `BSL-1.0`, `0BSD`, `CC0-1.0`, `Unlicense`). Complete version and license metadata can be reproduced from `Cargo.lock` via `cargo metadata --format-version 1`.

*(Note: `webpki-root-certs` under `CDLA-Permissive-2.0` is used only via `reqwest` in `dev-dependencies` for integration tests and is not linked into release binaries.)*

---

## 4. External Runtime Dependencies (Not Linked / Not Bundled)

`zelcage` invokes the following host system tools over OS process boundaries at runtime. They are **not** linked into or distributed with `zelcage` binaries and must be installed separately on the host Linux system:

| Tool | License | Role |
| --- | --- | --- |
| `zellij` (`>= 0.46`) | MIT | Headless terminal multiplexer inside each sandbox |
| `bubblewrap` (`bwrap`) | LGPL-2.0-or-later | Linux unprivileged namespace sandbox |
| `systemd` (`systemd-run`, `systemctl`) | LGPL-2.1-or-later | Per-session cgroup v2 resource scopes |
| `agg` (optional) | Apache-2.0 | Server-side `.cast` to GIF export |
