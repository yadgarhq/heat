# heat

The nightly memory heat decay. heat runs as a loop in its own Deployment. A
lease makes one replica act. That replica calls `memory`'s `AdjustHeat` verb in
bounded batches. heat skips seeded memories (ADR-1720, ADR-1722).

## Status: repository skeleton only

This repository holds the scaffolding copied from `yadgarhq/task`: the CI
caller workflows, the pre-commit hooks, Dependabot, the licence and the build
configuration. It holds none of task's code and no store client.

The binary returns at once. The stages in `plans/the-background-modules.md` in
`yadgarhq/docs` build the rest:

- H0: the `memoryapi` client (proto use).
- H1: the skeleton: boot, knobs and gRPC health (yaadgaar #1040).
- H2: the job. H3: the lease store. H4: the chart and its knobs.

Hooks that need a chart or a boot read are not in `.pre-commit-config.yaml`
yet. Its header comment names them and the stage that brings each one back.
