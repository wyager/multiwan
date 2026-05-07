# multiwan

A small WAN failover daemon for FreeBSD, macOS, and Linux. It pings a set of
test hosts on each configured interface, tracks each interface's health, and
runs a script to switch the active uplink when the picture changes.

## How it works

Every `--period` (default 3s), `multiwan` pings every `--test-host` on every
configured interface in parallel. A period **succeeds** for an interface if at
least one host replies, and **fails** if all hosts time out.

### State machine

Each interface is in one of three states:

```
                 fail_count fails           failover_count more fails
     ┌──────┐ ───────────────────► ┌─────────┐ ───────────────────► ┌─────┐
     │ GOOD │                      │ SKETCHY │                      │ BAD │
     └──────┘ ◄─────────────────── └─────────┘ ◄─────────────────── └─────┘
                 failover_count successes      recover_count successes
```

- `GOOD` → `SKETCHY` after `--fail-count` consecutive failed periods.
- `SKETCHY` → `BAD` after `--failover-count` more consecutive fails. Triggers
  a failover check.
- `BAD` → `SKETCHY` after `--recover-count` consecutive successful periods.
- `SKETCHY` → `GOOD` after `--failover-count` more consecutive successes.
  Triggers a failover check.

A single contrary observation resets the relevant counter. The `SKETCHY` state
exists so `multiwan` doesn't switch away from a still-good interface during a
brief blip on another one — it waits until things settle before deciding.

All interfaces start in `GOOD` at daemon startup, and **no script runs until a
real transition fires**. A failover check picks the lowest-priority-number
(highest-priority) interface that is currently `GOOD` and, if that's not the
currently-active one, runs the previous interface's `deactivate` script (if
configured) followed by the new interface's `activate` script.

## Build

```sh
cargo build --release
```

Requires Rust ≥ 1.88 (uses let-chains).

## Usage

```sh
sudo multiwan \
  --if igb0:1:/root/igb0.sh \
  --if igb1:2:/root/igb1.sh:/root/igb1-down.sh
```

`--if` syntax: `name:priority:activate[:deactivate]`. Repeat `--if` once per
interface. **Lower priority number = higher priority.** Names must be unique;
priorities must be unique. The `deactivate` script is optional.

ICMP raw sockets require root on all three target OSes, so the daemon must
run as root (or with `CAP_NET_RAW` on Linux).

### Options

| Flag                | Default                       | Meaning                                                                  |
| ------------------- | ----------------------------- | ------------------------------------------------------------------------ |
| `--if SPEC`         | (required, repeatable)        | `name:priority:activate[:deactivate]`                                    |
| `--period`          | `3` (seconds)                 | Time between probe rounds                                                |
| `--ping-timeout`    | `1` (seconds)                 | Per-ping timeout. Must be `< --period`.                                  |
| `--test-host IP`    | `1.1.1.1`, `8.8.8.8`, `9.9.9.9` | IPv4 hosts to ping. Repeat for multiple. Period succeeds if any replies. |
| `--fail-count`      | `3`                           | Consecutive failed periods needed for `GOOD → SKETCHY`                   |
| `--recover-count`   | `3`                           | Consecutive successful periods needed for `BAD → SKETCHY`                |
| `--failover-count`  | `3`                           | Same-direction periods inside `SKETCHY` needed to commit `GOOD` or `BAD` |

### Activate / deactivate scripts

Scripts are spawned with no arguments. They inherit `multiwan`'s stdio and
environment. Their job is whatever your network setup needs — flip a default
route, change a `pf`/`nftables` rule, run `dhclient`, etc.

`multiwan` only invokes a script during a failover check (i.e. after a real
`GOOD`/`BAD` transition where the best `GOOD` interface differs from the
currently-active one). It does *not* invoke any script at startup.

If `activate` returns a non-zero exit, `multiwan` logs an error and does not
update its notion of which interface is active; it will retry on the next
transition. If a `deactivate` ran successfully but the subsequent `activate`
failed, the daemon clears its "currently active" state.

## Logging

Uses `tracing` with an env-filter. By default it logs at `info`. To see the
per-host ping details, run with:

```sh
sudo RUST_LOG=multiwan=debug multiwan --if ...
```

`surge-ping` (the underlying ICMP library) emits its own `debug` line — `no
one is waiting for ICMP packet (...)` — when a raw ICMP socket sees a reply
that doesn't match an outstanding request. On systems where multiple raw ICMP
sockets coexist, all of them see all ICMP traffic, so this is normal noise
and can be filtered with `RUST_LOG=multiwan=debug,surge_ping=info`.

## Signals

`SIGINT` and `SIGTERM` exit cleanly. No other signals are handled.

## Caveats

- IPv4 only. IPv6 test hosts are rejected at startup.
- No persistence across restarts: state resets to `GOOD` for everything, so
  the first transition after a restart drives the next failover decision.
- Activate/deactivate scripts run sequentially in the daemon's main task; if
  one hangs, the probe loop hangs with it.
