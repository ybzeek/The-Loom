# Operations & Tools

## System Requirements
*   **OS**: Linux (Kernel 5.10+ recommended for io_uring)
*   **Architecture**: x86_64
*   **Rust**: 1.75+ (2021 edition)

---

## 1. The Recorder: `loom-weaver`

The primary service daemon for capturing the firehose.

### Basic Usage
```bash
cargo run --release --bin loom-weaver
```

### Configuration Flags
*   `--concurrency <N>`: Run N parallel websocket workers (default: 1). Use 4-8 for backfilling.
*   `--collection <NSID>`: Filter stream. Example: `--collection app.bsky.feed.post`. Can specify multiple times.
*   `--backfill-start <ISO8601>`: Start from a past point (e.g. `2025-01-01T00:00:00Z`).
*   `--exclude-likes`: Drops `app.bsky.feed.like` events (saves ~50% storage).
*   `--exclude-follows`: Drops `app.bsky.graph.follow`.

---

## 2. Rehydration: `rehydrate`

Convert `.loom` archives back to Jetstream-compatible JSONL format.

**Usage:**
```bash
cargo run --release --bin rehydrate -- \
    --file archives/loom_1769320096.loom \
    --output restored.jsonl
```

**Options:**
*   `--file` (`-f`): Path to .loom archive
*   `--output` (`-o`): Output JSONL file path (defaults to stdout if not specified)

This is the core witness capability - proving archives can reconstruct the original firehose.

---

## 3. Integrity Verification: `verify_live`

Regression testing tool that connects to live Jetstream and verifies the data pipeline.

**Process:**
1.  Connects to Jetstream.
2.  Compresses/Serializes event to LBF.
3.  Decompresses/Deserializes LBF back to a struct.
4.  Performs Deep Equality check between Input and Output.
5.  Panics if even 1 bit differs.

**Usage:**
```bash
cargo run --release --bin verify_live
```

Runs for 10,000 events and exits with a success report.

---

## 4. Cryptographic Hashing: `loom-hashify`

Generate SHA256 integrity manifests for archives.

**Generate manifest:**
```bash
./target/release/loom-hashify --file archives/loom_123.loom
```

**Verify existing manifest:**
```bash
./target/release/loom-hashify --verify archives/loom_123.manifest.json
```

**Hash all archives in a directory:**
```bash
./target/release/loom-hashify --dir archives/
```

Manifests include:
- Full file SHA256 hash
- Per-block SHA256 hashes
- Block timestamps and offsets
- Creation timestamp for provenance

---

## 5. Search: `loom-grep`

High-speed parallel searching tool using rayon.

**Usage:**
```bash
# Search for text content
cargo run --release --bin loom-grep -- "bitcoin"

# Filter by DID
cargo run --release --bin loom-grep -- --did "did:plc:abc123"

# Filter by collection
cargo run --release --bin loom-grep -- --collection "app.bsky.feed.post"

# Search specific file
cargo run --release --bin loom-grep -- --file archives/loom_123.loom "query"

# Verbose (full JSON output)
cargo run --release --bin loom-grep -- -v "query"
```

---

## 6. Time-Range Playback: `loom-player`

Replay archives with time filtering.

**Usage:**
```bash
# Play all discovered archives
cargo run --release --bin player -- --discover

# Filter by time range
cargo run --release --bin player -- --discover \
    --since "2026-01-24T10:00:00Z" \
    --until "2026-01-24T12:00:00Z"

# Scan only (no output, just count)
cargo run --release --bin player -- --discover --scan-only

# Verbose output (full JSON)
cargo run --release --bin player -- --file archives/loom_123.loom -v
```

---

## 7. Data Export: `loom-export`

Export to CSV for data science workflows.

**Usage:**
```bash
cargo run --release --bin loom-export -- \
    --file archives/loom_123.loom \
    --output posts.csv
```

Output includes: `timestamp_ingest, did, collection, created_at, language, content_length, content_sample`

---

## 8. Archive Audit: `audit`

Validate archive structure and block integrity.

**Usage:**
```bash
cargo run --release --bin audit -- archives/loom_123.loom
```

Reports:
- Block count and sizes
- Record type distribution
- Any malformed blocks

---

## 9. Index Server: `loom-index`

HTTP API for searchable indices.

**Start server:**
```bash
cargo run --release --bin loom-index
```

**Endpoints:**
- `POST /ingest` - Index a .loom file: `{"file_path": "archives/loom_123.loom"}`
- `GET /search?q=tag:cats` - Search by tag
- `GET /search?q=lang:en` - Search by language
- `GET /search?q=tag:cats lang:en` - AND query
- `GET /stats` - Index statistics
- `GET /status` - Server health
- `GET /locate/:timestamp` - Find nodes with exact timestamp
- `GET /locate?from=X&to=Y` - Find nodes in time range
- `POST /announce` - Register a witness node

Index persists to `index_data/` directory.

---

## 10. Witness Node: `loom-fiber`

Distributed archive sharing network.

**Start a witness node:**
```bash
cargo run --release --bin loom-fiber -- serve --port 3030
```

**With index announcement:**
```bash
cargo run --release --bin loom-fiber -- serve \
    --port 3030 \
    --public-url http://my.server:3030 \
    --index http://index.server:8000
```

**Sync from a peer:**
```bash
cargo run --release --bin loom-fiber -- sync http://peer.ip:3030
```

**Endpoints (when serving):**
- `GET /list` - List available archives
- `GET /download/:filename` - Download an archive
- `GET /status` - Node health

---

## File Formats

### Archive Files (`.loom`)
Binary LBF format with Zstd compression. See [Loom_Binary_Format.md](Loom_Binary_Format.md).

### Manifest Files (`.manifest.json`)
JSON with SHA256 hashes:
```json
{
  "version": 1,
  "filename": "loom_123.loom",
  "file_size": 134528214,
  "file_hash": "ce630b1...",
  "block_count": 844,
  "block_hashes": [...]
}
```

### Cursor File (`ingest_cursor.txt`)
Plain text with last processed Jetstream cursor (microseconds timestamp).

---

## Key Differences in v5/v6

### Self-Contained Archives
Each `.loom` file now embeds its own identity table:
- **No external `identity.fst` required**
- Archives are fully portable between machines
- Any peer can read any archive without coordination

### Instant Startup
Previous versions required loading a large FST file at startup (~90 seconds for 76M+ identities). 
Current version starts instantly - identity resolution is per-archive.
