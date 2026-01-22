# Phase 2 Design: The Loom Weaver & The `.loom` Format

## 1. Objective
Build a high-throughput **"Recorder"** (`loom-weaver`) that captures the realtime Bluesky Firehose (Jetstream), compresses it using the Identity Engine, and writes it to a portable, replayable **"Flight Recorder"** format (`.loom`).

## 2. The `.loom` File Format
A binary, append-only log format designed for streaming read/write access. It is agnostic to the storage medium (disk, S3, IPFS).

### File Structure
```
[HEADER (16 Bytes)]
  - Magic Bytes (4b): "LOOM"
  - Version (2b): 0x0001
  - Reserved (10b): Future flags (compression type, etc.)

[DATA BLOCKS (Variable)]
  - [Block Header]
    - Timestamp (u64): Microseconds since epoch
    - Event Type (u8): (Commit=1, Identity=2, Account=3)
    - Identity ID (u32): The LoomID (Mapped from DID)
    - Payload Length (u32): Length of the following data
  - [Payload]
    - Raw bytes (Zstd compressed JSON or DAG-CBOR)
```

### Why this format?
1.  **Identity ID (u32)**: Saves ~32-64 bytes per record vs storing the DID string.
2.  **Streaming Friendly**: A player can start reading from the middle if they find a block boundary (we can add sync markers if needed, but sequential is fine for now).
3.  **Universal**: Any language can write a parser for this.

## 3. Architecture: `loom-weaver`

### Components

#### A. The Firehose (Input)
-   **Crate**: `tokio-tungstenite`
-   **Task**: Connects to `wss://jetstream1.bsky.network/subscribe`.
-   **Role**: Pushes raw `serde_json::Value` or `Bytes` into a bounded channel (`DataPipeline`).

#### B. The Translator (Processing)
-   **Role**: Enriches raw data with LoomIDs.
-   **State**: Holds the `IdentityDictionary`.
-   **Concurrency Strategy**:
    -   **Shared Access**: Wrapped in `Arc<RwLock<IdentityDictionary>>`.
    -   **Fast Path (Read)**: 99.9% of DIDs are in the FST (Phase 1). We acquire a `read` lock to lookup `u32`. This is non-blocking for other readers.
    -   **Slow Path (Write)**: If a DID is *not* found (New User), we upgrade to a `write` lock, mint a new ID, and update the Hot Map.
    -   **Optimization**: Use a "Sharded Lock" or "Batch Updates" to prevent the Writer from stalling the Readers during high traffic.

#### C. The Scribe (Output)
-   **Role**: Writes the `.loom` binary stream.
-   **Logic**:
    -   Maintains a generic `Write` handle (File, etc.).
    -   Buffers writes (using `BufWriter`) to avoid thrashing the disk.
    -   **Rotation**: Automatically closes `archive_timestamp.loom` and starts a new one every X minutes or Y megabytes to keep files shareable (e.g., 1GB chunks).

## 4. Workflows

### 4.1. The "Live" Flow
1.  Jetstream Event -> `{"did": "did:plc:alice", "kind": "commit", ...}`
2.  Translator -> Lookup "did:plc:alice" -> Returns `10502`.
3.  Scribe -> Writes: `[Time][Kind:1][ID:10502][Len][Payload]`
4.  Result -> 60% smaller than raw JSON.

### 4.2. The "Replay" Flow (Future)
1.  User opens `archive.loom`.
2.  Reader parses generic header.
3.  Reader hits `ID:10502`.
4.  Reader queries local `identity.fst` -> "did:plc:alice".
5.  Reader reconstructs JSON -> `{"did": "did:plc:alice", ...}`
6.  Emits to socket.

## 5. Implementation Roadmap
1.  **Refactor `loom-core`**: Make `IdentityDictionary` thread-safe (Arc/RwLock friendly).
2.  **Create `loom-weaver` binary**:
    -   Setup Websocket.
    -   Implement the Binary Writer struct.
3.  **Run & Measure**: Verify throughput matches the 100k/s target.
