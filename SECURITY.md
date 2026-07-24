# Security policy

## Supported versions

Security fixes are provided for the latest published minor release. Pre-release
builds receive fixes on the default branch.

## Reporting a vulnerability

Please use GitHub's private vulnerability reporting for this repository. Do not
open a public issue with exploit details. Include the affected version, a
minimal reproducer, impact, and any suggested remediation. We will acknowledge
complete reports within five business days and coordinate disclosure after a
fix is available.

## Security boundary

Weave is an embedded authorization library, not an identity provider or a
network service. Applications must authenticate callers, protect model and
relationship write access, and treat every result except `allowed === true` as
unauthorized.

LMDB storage is supported only on local filesystems. Network filesystems and
concurrent environment configurations for the same path are unsupported.
Models, tuples, witnesses, backups, and logical exports are plaintext at rest;
use host-level access controls and encryption where required.
