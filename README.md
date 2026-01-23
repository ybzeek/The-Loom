# The Loom 🧵

**A high-performance, autonomous archiver for the AT Protocol (Bluesky) Firehose.**

The Loom is a proof-of-concept research project demonstrating that the "Global Public Square" can be indexed and archived locally on consumer hardware. It rejects the assumption that recording a social network requires a data center.

By utilizing aggressive dictionary compression and efficient identity mapping, The Loom captures the full realtime Bluesky firehose (~500-1000 events/sec average, 6.5k+ peak) with minimal resource usage.

---

## 🚀 Performance Highlights

- **Hardware**: Developed and tested on a 2019 Ryzen 5 3600 + HDD.
- **Throughput Capacity**: Tested at **6,500+ writes/second** (during backfill).
- **Live Load**: <5% CPU usage at standard network traffic (~600 ops/s).
- **Storage Efficiency**: 
  - Raw JSON: ~130 GB/day (Est).
  - **Loom Archive**: ~11.4 GB/day (Verified).
  - *Experimental "Crusher" Build*: Projected **~1.0 GB/day** (Verified 91% compression on sample).

## 🏗 Architecture

The project is a Rust workspace divided into specialized crates:

### 1. `loom-core` (The Brain)
- **Identity Engine**: Maps 30M+ string DIDs (`did:plc:abcdef...`) to 4-byte `u32` integers.
- **Tech**: Uses `fst` (Finite State Transducers) for static lookups and a memory-mapped hot-cache for new users.
- **Impact**: Removes ~32-64 bytes of redundancy *per record*, saving gigabytes daily.

### 2. `loom-weaver` (The Recorder)
- Connects to the Jetstream websocket (Zstd compressed stream).
- Performs real-time structure optimization (strips redundant JSON keys).
- Writes to the append-only `.loom` binary format.
- **Features**:
  - `Time Travel`: Can backfill history using `--replay-from`.
  - `Smart Filtering`: Option to exclude "Likes" and "Follows" to focus on the Witness Log (Text/Content).

### 3. `player` (The VCR)
- A CLI tool to "Seek" and "Replay" history from the local `.loom` archives.
- **Instant Seek**: Skips compressed blocks to find specific timestamps without decoding.
- **Discovery**: Auto-detects archives in the library.

### 4. `loom-grep` (The Search Engine)
- A highly optimized offline search tool for `.loom` archives.
- **Filtering**: Search by text content, DID (User ID), or collection type (e.g., `app.bsky.feed.post` only).
- **Speed**: Optimized to skip non-matching user blocks without decompression when filtering by DID.
- **Usage**: `cargo run --release --bin loom-grep -- "search term" --verbose`

### 5. `loom-print` (The Printing Press) 🖨️
- **The Doomsday Feature**: Converts binary `.loom` archives into human-readable HTML files.
- **Why?**: If the network goes down, you don't need a specialized reader—just a web browser.
- **Usage**: `cargo run --release --bin loom-print -- --file archives/my_archive.loom --output index.html`

### 6. `loom-census` (The Demographies)
- **The Report**: Generates a statistical breakdown of the collected artifacts.
- **Output**: Unique identity count, top languages, and activity distribution.
- **Usage**: `cargo run --release --bin loom-census`

### 7. `loom-export` (The Data Mine) ⛏️
- **The Moneymaker**: Converts the archive into high-value CSV datasets.
- **Business Use**: Export "All Crypto Tweets 2025" or "Brand Mentions" for analysis in Excel, Tableau, or Python.
- **Usage**: `cargo run --release --bin loom-export -- --file archives/data.loom --output analysis.csv`

## 💾 The `.loom` Format

A bespoke binary format designed for streaming read/write:

```
[HEADER 16b] :: [TIMESTAMP 8b] [ID 4b] [LEN 4b] [PAYLOAD (Zstd Compressed)]
```

This format allows for linear scanning speeds far exceeding standard databases on spinning disk drives, as it minimizes random I/O.

## 🛠 Usage

### 1. Build
```bash
cargo build --release
```

### 2. Run the Recorder
```bash
# Standard mode
./target/release/loom-weaver

# Time Travel (Backfill from yesterday)
./target/release/loom-weaver --replay-from "2026-01-21T12:00:00Z"
```

### 3. Replay / Search
```bash
# Play back specific window
./target/release/player --discover --since "2026-01-22T14:00:00"

# Verbose inspection
./target/release/player --file archives/loom_latest.loom --verbose
```

## 🤖 Engineering Methodology (The "Vibe Coding" Stack)

The Loom was built using an AI-Assisted workflow (Gemini 3 Pro + Copilot), but the architecture was derived through a process of **Constraint-Driven Engineering**.

Instead of accepting standard boilerplate, the development followed strictly human-imposed constraints:
1.  **The "No Database" Constraint**: Rejection of SQL/NoSQL solutions due to Write-Ahead-Log (WAL) IOPS overhead on consumer HDDs.
2.  **The "Consumer Hardware" Constraint**: The system was forced to run on a Ryzen 5 3600, requiring data structures that fit in L3 Cache (Identity FST) rather than RAM-heavy HashMaps.
3.  **The "Physics of Storage" Constraint**: Rejection of standard JSON redundancy, forcing the exploration of Dictionary-Trained Zstd compression.

**The Human Role**: Architect (Defining constraints, identifying bottlenecks, auditing output).
**The AI Role**: Implementation (Writing Rust syntax, generating FST logic, optimizing bit-packing).

This project demonstrates that high-performance systems engineering is accessible via natural language interface if the *architectural constraints* are correctly defined by the user.

## ⚖️ Ethics & Philosophy

The Loom was built to explore the "Friction of Memory." As the social web becomes decentralized, the ability to archive it becomes democratized. This tool proves that "The Global Witness Log" is technologically feasible for individuals, raising important questions about privacy, deletion, and the permanence of digital speech.

*Note: This tool respects the public nature of the firehose but acknowledges the ethical weight of immutable archiving.*

---

**Author**: Zac  
**Status**: Research Prototype / Proof of Concept
**Tech Stack**: Rust, Tokio, Tungstenite, Zstd, FST, Serde
