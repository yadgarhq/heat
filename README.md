# heat

The nightly memory heat decay. heat runs as a loop in its own Deployment. A
lease makes one replica act. That replica calls `memory`'s `AdjustHeat` verb in
bounded batches. heat skips seeded memories (ADR-1720, ADR-1722).

## Status: the skeleton (H1)

heat boots, reads its knobs and serves gRPC health. It does not run the pass
yet.

- **Knobs.** heat reads the seven knobs of the plan's Knobs table:
  `MEMORY_HOST`, `MEMORY_PORT`, `MEMORY_REQUEST_TIMEOUT_SECONDS`,
  `DECAY_FACTOR`, `SCHEDULE_HOUR_UTC`, `BATCH_SIZE` and `LEASE_SECONDS`.
  Each has no compiled-in default (ADR-0569). A knob that is unset, empty or
  outside its range refuses the boot, and the refusal names it.
- **Transport.** heat also reads the estate's transport knobs: `LISTEN`,
  `METRICS_LISTEN`, the `LISTEN_TLS_*` and `LISTEN_*` limits, and the
  `MEMORY_TLS_*` knobs. It reads the rotation schedule from the mounted
  `/etc/yadgar/config/shared/shared.yaml`.
- **Health.** heat serves `grpc.health.v1.Health` as `SERVING`, and gRPC
  reflection. Reflection lists Health and itself, and no other service.
- **The caller.** With `MEMORY_TLS_ENABLED` "1", heat presents the client leaf
  `heat-caller` to `memory`. A leaf with another common name, or no leaf,
  refuses the boot (ADR-1834).
- **No store.** heat has no `sqlx` and no `yadgar-store`. Its lease store is
  `heat-db`, reached through its gRPC client (H3).
- **The lease (H3).** `HEAT_DB_ENABLED` is "1" or "0", with no default. With
  "1", heat reads `HEAT_DB_HOST`, `HEAT_DB_PORT`, `HEAT_DB_HOLDER` (the pod
  name, 1 to 128 bytes), `HEAT_DB_REQUEST_TIMEOUT_SECONDS` and the
  `HEAT_DB_TLS_*` knobs, and presents the `heat-caller` leaf to `heat-db`. With
  "0", heat never acts. On SIGTERM heat releases the lease. The chart side of
  these knobs is H4.

The stages in `plans/the-background-modules.md` in `yadgarhq/docs` build the
rest:

- H0: the `memoryapi` client (proto use). Done.
- H1: the skeleton: boot, knobs and gRPC health (yaadgaar #1040). This stage.
- H2: the job. H3: the lease store client. H4: the chart and its knobs.

Hooks that need a chart or a boot read are not in `.pre-commit-config.yaml`
yet. Its header comment names them and the stage that brings each one back.
