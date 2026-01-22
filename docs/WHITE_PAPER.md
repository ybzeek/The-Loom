# The Loom: High-Throughput Archival of the AT Protocol Firehose on Commodity Hardware

**Author**: Zac  
**Date**: January 22, 2026

---

## 1. Abstract

The relentless growth of decentralized social networks presents a unique data engineering challenge: the "Firehose." The AT Protocol (Bluesky) emits a public stream of all network events, currently estimated at over 130 GB/day of raw JSON. Conventional wisdom suggests that capturing, indexing, and storing this stream requires distributed cloud infrastructure (e.g., Kafka clusters, NVMe arrays).

This paper presents **The Loom**, a proof-of-concept ingestion engine implemented in Rust. By leveraging finite state transducers (FST) for identity compression, dictionary-trained Zstd algorithms, and an append-only binary log structure, The Loom achieves sustained ingestion rates exceeding **6,500 events/second** on a 2019 consumer desktop (Ryzen 5 3600), with less than 1% CPU utilization during typical loads.

## 2. Problem Statement

The "Firehose" (Jetstream) poses three distinct resource exhaustion risks for consumer hardware:

1.  **Storage Volume**: Raw JSON serialization is verbose. Repeating string keys (`"did"`, `"time"`, `"kind"`) and metadata creates significant overhead.
2.  **Identity Cardinality**: The network contains over 30 million unique DIDs (`did:plc:...`). Storing these as repeated strings is inefficient; maintaining a lookup table in RAM using standard HashMaps incurs massive pointer overhead.
3.  **Write Amplification**: Traditional databases (Postgres/SQLite) introduce Write Ahead Logs (WAL) and B-Tree rebalancing, which saturates the IOPS of standard mechanical hard drives (HDD) at high ingestion rates.

## 3. Architecture & Optimizations

The Loom addresses each bottleneck through specific systems engineering choices.

### 3.1 Identity Resolution (The `u32` Mapping)

The most redundant data field is the DID (Decentralized Identifier), a ~32-byte string present in every record.
To optimize this, The Loom implements a bidirectional mapping: `String(DID) <-> u32(ID)`.

*   **Naive Approach**: `HashMap<String, u32>` in Rust.
    *   *Problem*: High heap overhead. A `String` in Rust is 24 bytes (ptr, cap, len) + the heap allocation. 30M entries would exceed 4-6GB of RAM quickly.
*   **The Loom Approach**: `fst` (Finite State Transducers) + Hot Map.
    *   **Cold Storage**: Older identities are stored in an immutable, memory-mapped FST on disk. FSTs share common prefixes, compressing the dataset by 80-90% compared to raw strings.
    *   **Hot Storage**: Only new/unknown identities are held in a mutable `BTreeMap` until the next rotation.
    *   **Result**: We map 30M+ identities with a memory footprint efficiently handled by the OS page cache, replacing 32-byte strings with 4-byte integers in the final storage.

### 3.2 Storage Format: Zstd-Dictionary Log

Files are stored as immutable, append-only binary logs (`.loom`).

**Binary Layout:**
```text
[  Timestamp (8b)  ][  LoomID (4b)  ][  Len (4b)  ][  Payload (N bytes)  ]
```

**Payload Compression:**
Small JSON objects (200-500 bytes) typically compress poorly because the dictionary overhead is large relative to the payload.
The Loom utilizes **Zstd Dictionary Compression**:
1.  A static dictionary (trained on representative AT Proto events) is loaded at startup.
2.  The compressor references this dictionary, allowing it to de-duplicate common JSON keys (`"collection"`, `"text"`, `"createdAt"`) across the entire stream.
3.  **Result**: We consistently achieve high compression ratios even on individual small records.

### 3.3 Concurrency Model

The application uses the `tokio` async runtime.
*   **Pipeline**: The Websocket consumer pushes raw bytes into a bounded channel.
*   **The Weaver**: A dedicated worker thread pulls from the channel, performs the Identity Lookup (Read-Optimized Lock), transforms the JSON, and writes to the buffered output.
*   **IO Isolation**: By buffering writes (8KB - 64KB blocks), we align disk I/O with the physical sector size of the HDD, preventing thrashing.

## 4. Performance Evaluation

**Test Environment:**
*   **CPU**: AMD Ryzen 5 3600 (6-Core, 2019).
*   **RAM**: 32 GB DDR4.
*   **Storage**: 5400 RPM HDD (Archives), SSD (System).

**Benchmarks:**
*   **Backfill Throughput**: during historical replay, the system sustained **6,500 operations/second**.
*   **Live Latency**: Process-to-Disk latency is negligible (<5ms).
*   **Compression Efficiency**:
    *   Raw Input: ~130 GB/Day (Projected).
    *   Loom Archive (Full): ~15 GB/Day.
    *   **Reduction**: ~8.6x storage savings without data loss.

## 5. Future Research: "The Crusher" (Validated)

An experimental branch ("The Crusher") explores Schema-Aware Binary Packing. By discarding JSON entirely and encoding semantic fields (Post Text, timestamp deltas, enum-mapped event kinds) into a packed binary struct, we achieved drastic reductions.

**Jan 2026 Benchmark Results:**
*   **Input**: Standard `.loom` archive (Zstd-Dictionary JSON).
*   **Output**: `.dust` High-Fidelity Binary Format.
*   **Compression Ratio**: **91% reduction** (11x smaller than `.loom`).
*   **Daily Footprint**: **~1.03 GB/Day** for the full Global Stream (Text, Replies, Likes, Follows).

**Implication**: The entire annual history of the network (365 days) fits on a 400GB MicroSD card.

## 6. Conclusion

The Loom demonstrates that the "Big Data" of decentralized social networks can be demystified. Through aggressive data structure optimization and low-level binary formats, the cost of archiving the public square is reduced from "Enterprise" to "Consumer" levels.

This suggests a future where network redundancy is maintained not by large institutions, but by a mesh of independent, sovereign witness nodes.

---
**Repository**: Private
**License**: Proprietary / Research