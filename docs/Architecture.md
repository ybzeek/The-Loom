# Architecture & Design

## System Overview

The Loom is designed as a **Stream Processor**. Instead of acting as a traditional database (which requires random access and indexing overhead), it acts as a linearized log recorder with full rehydration capability.

### Core Principle: The Witness Problem

The Loom solves the "witness problem" for Bluesky: **proving that archived data accurately represents what was on the network at a given time**. This requires:

1. **Lossless Capture**: Every field from Jetstream must be preserved
2. **Full Rehydration**: Archives must be reconstructable to original JSONL format
3. **Cryptographic Proof**: SHA256 manifests provide tamper-evident verification

---

## 1. Ingestion Pipeline (`loom-weaver`)

The core binary operates on a hot loop:

1.  **WebSocket Connection**: Connects to `wss://jetstream2.us-east.bsky.network/subscribe`
2.  **Buffer**: Reads messages into a 512KB compression buffer
3.  **Resolve**: Converts string DIDs to `u32` IDs using an in-memory `fst` map
4.  **Transmute**: Deserializes JSON and repacks into LBF (Loom Binary Format)
5.  **Flush**: Compresses buffer as Dictionary-Zstd Frame, appends to active file

### Shuttle System

Records are batched into "shuttles" - compressed blocks containing multiple LBF records:

```
[File Header: 16 bytes]
[Shuttle 1: Time(8) + Count(4) + Len(4) + ZstdPayload(N)]
[Shuttle 2: ...]
...
```

Each shuttle is independently decompressible, enabling random access by time.

---

## 2. Identity Resolution (Per-Archive Local IDs)

A critical bottleneck in graph data is the repetition of string identifiers.

*   **The Problem**: A DID is ~32 bytes (e.g., `did:plc:z7crvpbb53lsu5k3okxs7yon`)
*   **The Solution**: Map every unique DID to a local `u32` (4 bytes) within each archive
*   **Implementation**: Per-archive `HashMap<String, u32>`
    *   **Assignment**: Sequential IDs (0, 1, 2...) as DIDs are encountered
    *   **Storage**: Embedded identity table at end of each `.loom` file
    *   **Effect**: Reduces graph edge size by ~87%

### Self-Contained Archives

Each `.loom` file embeds its own identity table, making archives **completely portable**:

```
[Header: 16 bytes]
[Shuttles...]
[Identity Table: Zstd compressed]
[Footer: 16 bytes with offset/length/checksum]
```

**No external files required** - any peer can read any archive without coordination.

---

## 3. Loom Binary Format (LBF v5)

Schema-aware binary serialization supporting 15 record types:

| ID | Type | Description |
|----|------|-------------|
| 0 | Json | Fallback for unknown schemas |
| 1 | Like | Social like |
| 2 | Post | Text post (most complex) |
| 3 | Follow | Graph edge |
| 4 | Repost | Share |
| 5 | Block | Block user |
| 6 | Delete | Deletion tombstone |
| 7 | ThreadGate | Thread rules |
| 8 | Profile | Profile update |
| 9 | PostGate | Post rules |
| 10 | ListItem | List membership |
| 11 | FeedGenerator | Custom feed |
| 12 | GraphListBlock | Block entire list |
| 13 | ActorStatus | User status |
| 14 | ChatDeclaration | DM settings |

See [Loom_Binary_Format.md](Loom_Binary_Format.md) for byte-level specification.

---

## 4. File Rotation & Persistence

To ensure data safety and manageability:

*   **Rotation Triggers**:
    *   Size > 2 GB
    *   Time > 15 Minutes
*   **Cursor Persistence**:
    *   Every batch flush updates `ingest_cursor.txt`
    *   On restart, sends `?cursor={last_cursor}` to Jetstream
    *   **Result**: Zero data gaps even if process crashes

---

## 5. Rehydration Pipeline

The inverse of ingestion - converts `.loom` archives back to JSONL:

```
.loom file → Read Footer → Decompress Identity Table → Decompress Shuttles → Unpack LBF → Resolve DIDs → Build JSON → JSONL
```

**Key Components:**
- `LbfReader`: Safe buffer reader with bounds checking
- Embedded identity table provides DID reverse lookup
- Full reconstruction of all 15 record types including embeds

Verified with 1.89M events achieving byte-perfect reconstruction.

---

## 6. Indexing Layer (`loom-index`)

Optional search capabilities built on top of archives:

*   **Storage**: Sled embedded database for persistence
*   **Index Types**:
    *   `tag:{hashtag}` → RoaringBitmap of user IDs
    *   `lang:{code}` → RoaringBitmap of user IDs
*   **Queries**: AND queries across terms

The indexer uses `LbfReader::skip_embed()` to properly parse posts with complex embeds.

---

## 7. Distributed Network (`loom-fiber`)

Peer-to-peer archive sharing:

```
┌─────────────────┐     ┌─────────────────┐
│  loom-fiber     │────▶│  loom-index     │
│  (Witness Node) │     │  (Registry)     │
└────────┬────────┘     └────────┬────────┘
         │                       │
         │ /announce             │ /locate
         │                       │
         ▼                       ▼
    ┌─────────┐            ┌─────────┐
    │ Archives│            │ Clients │
    └─────────┘            └─────────┘
```

*   **Witness Nodes**: Serve archives via HTTP, announce to index
*   **Index Service**: Registry of who has what time ranges
*   **Sync**: Pull archives from peers

---

## 8. Integrity Verification

Multiple layers of verification:

1. **`verify_live`**: Real-time pack/unpack comparison against live stream
2. **`audit`**: Block structure validation
3. **`loom-hashify`**: SHA256 manifests for archives
4. **`rehydrate`**: Full reconstruction test

---

## 9. Sharding (Concurrency)

For high-throughput backfills (~20k events/sec):

*   Command: `--concurrency N`
*   Mechanism: Appends `?partitions={i}/{N}` to websocket URL
*   Effect: Jetstream splits firehose by DID hash, enabling parallel workers

---

## 10. Deployment Topology

The Loom is "Local First" - works on consumer hardware:

*   **CPU**: JSON parse + Zstd compression (Ryzen 5 handles full load)
*   **RAM**: ~200MB baseline (no external files required)
*   **Disk**: Sequential writes only - HDD is sufficient
*   **Network**: ~5k events/sec from Jetstream (~10 Mbps sustained)

### Recommended Setup

```
Consumer PC          OR          VPS
──────────────                   ─────
- 4 cores                        - 2 vCPU
- 4 GB RAM                       - 2 GB RAM
- 500 GB HDD                     - 200 GB SSD
- Residential ISP                - 100 Mbps
```

---

## 11. Historical Data Limitations

**The Loom captures what it can see.**

| Source | Availability |
|--------|--------------|
| Real-time | ✅ Everything from the moment `loom-weaver` starts |
| Backfill | ⚠️ Limited by Jetstream's retention window (days to weeks) |
| Genesis | ❌ Full network history from Feb 2023 not available |

### The Cold Start Problem

If you start The Loom today, you cannot recover data that was never archived:

- **PDS servers respect deletes** - deleted content is gone
- **Jetstream is a relay, not an archive** - limited retention window
- **No known public historical archives exist** (as of this writing)

**This is exactly why The Loom needs to exist** - to ensure this gap doesn't grow larger.

### Archive Coverage

When sharing or receiving archives, always verify:
1. Time range covered (check filenames: `loom_{timestamp}.loom`)
2. SHA256 manifest integrity (`loom-hashify`)
3. Successful rehydration test
