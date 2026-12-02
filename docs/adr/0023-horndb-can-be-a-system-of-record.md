# ADR-0023: HornDB can be a system of record

**Status:** Accepted

**Date:** 2026-12-02

**Source:** Project direction set by the HornDB owner. The first consumer is Worklode's plan to keep its intent facts in HornDB (`WL-1517`).

## Context

A **system of record** is the durable home of data: the one store whose copy is authoritative.

ADR-0016 recorded what the Sunstone data-platform asked of HornDB: be a reasoning view over an external system of record. It declined the system-of-record role "by design", leaving durability, transactions, branches/tags and time-travel to the external store.

Since then the storage layer has gained most of what a system of record needs:

- **Persistent dictionary** (HDB-57): term ids survive a restart.
- **Write-ahead log and crash recovery** (HDB-58): every write batch is fsynced before it reaches the in-memory tier, and `Store::open` replays the log over the last checkpoint.
- **MVCC with snapshot isolation**: readers see a stable snapshot while a single writer commits.
- **`serve` on the logged store** (HDB-233): a SPARQL Update answered with success is already on disk. A directory lock stops a second process from opening the same store, and checkpoints run in the background.

Worklode now plans to move its intent facts (documents, rules and their edges) from Postgres to HornDB as their system of record (`WL-1517`).

## Decision

HornDB supports two roles:

1. **Reasoning view over an external system of record.** This is ADR-0016's role, and its four capabilities still apply.
2. **System of record for the data written to it.** HornDB is the authoritative, durable copy.

A deployment picks one role per dataset. Role 2 is a product goal, not an accident of the storage work, so its guarantees are tested as correctness requirements:

- **Durability.** Every acknowledged write survives a crash at any point (HDB-355).
- **Write-time validation.** An update that violates the dataset's SHACL shapes is rejected before it is stored (HDB-356).
- **Operations.** Backup, restore and a deployable package exist (HDB-358).

This ADR does not decide these points:

- **Transaction scope beyond one request.**
- **Branches, tags and time-travel.** They stay out of scope until a consumer needs them.
- **Text and vector search over HornDB-owned data.** HDB-357 decides this.

## Consequences

- ADR-0016's "declined by design" exclusion of the system-of-record role no longer holds. Its status records that. Its reasoning-view capabilities are unchanged.
- Durability and recovery bugs are correctness bugs, with the same priority as wrong query answers.
- Storage format changes need a migration path for existing stores, because a system of record cannot be rebuilt from a source elsewhere.
- No conflict with ADR-0001: none of its non-goals concern storage roles.

## Related

- ADR-0016: reasoning view over an external system of record (partly superseded by this ADR).
- ADR-0018: one typed WAL; the storage commit version is the engine's logical clock.
- `WL-1517`: Worklode design for HornDB as system of record for intent facts.
- HDB-355, HDB-356, HDB-357, HDB-358: the prerequisites `WL-1517` files against HornDB.
