# SigmaOS-container-runtime

OCI container runtime: image unpacking plans, container config generation, namespace/cgroup setup specs, and lifecycle state machine for SigmaOS

## Overview

`SigmaOS-container-runtime` — OCI container runtime: image unpacking plans, container config generation, namespace/cgroup setup specs, and lifecycle state machine for SigmaOS. It follows the fleet-wide
engineering principles: single responsibility, fail-fast errors, secure
defaults, AAA-tested code, and SigmaOS identity only.

## Component Contract

See `COMPONENT.toml` for the machine-readable contract (`provides`,
`depends_on`, maturity). See `AGENTS.md` for agent/contributor rules.

## See Also

- [SigmaOS](https://github.com/AaryanSinghChauhan09/SigmaOS) — fleet connector and registry
