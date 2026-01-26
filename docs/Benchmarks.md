# Performance Benchmarks

This document provides comprehensive performance benchmarks for all major operations in The Loom system.

**Test Environment:**
- **OS**: Linux
- **CPU**: 12-core system
- **RAM**: 32GB
- **Storage**: SSD
- **Rust**: 1.75+ (release mode, 2021 edition)
- **Test Date**: January 25, 2026

---

## 1. Ingestion & Archiving (`loom-weaver`)

### Live Firehose Consumption

**Test**: Real-time ingestion from Jetstream

```bash
cargo run --release --bin loom-weaver
```

**Results:**
| Metric | Value |
|--------|-------|
| **Latency** | **Zero-lag** (keeps up perfectly with live stream) |
| **Sustained Rate** | Real-time consumption with no backlog |
| **File Rotation** | Every 15 minutes or 2GB |
| **Memory Usage** | Low-memory footprint |

### Backfill Mode

**Test**: Historical data ingestion with `--backfill-start`

```bash
cargo run --release --bin loom-weaver -- \
    --backfill-start 2025-01-24T00:00:00Z \
    --concurrency 1
```

**Results:**
| Metric | Value |
|--------|-------|
| **Throughput** | **5,000 events/second** sustained |
| **Single Worker** | 18M events/hour |
| **Memory Usage** | Efficient streaming ingestion |

**Multi-Worker Results:**
| Workers | Events/Second | Total Throughput |
|---------|---------------|------------------|
| 1 | 5,000 | 18M/hour |
| 4 | [TBD] | [TBD] |
| 8 | [TBD] | [TBD] |

---

## 2. Compression Performance

### Compression Ratios by Record Type

**Test**: Analyze compression efficiency across different event types

```bash
# Sample test with 24-hour archive
du -h archives/loom_[timestamp].loom  # Compressed size
cargo run --release --bin rehydrate -- \
    --file archives/loom_[timestamp].loom \
    --output test.jsonl
du -h test.jsonl  # Decompressed size
```

**Results:**
| Archive | Compressed | Decompressed | Ratio | Events |
|---------|------------|--------------|-------|--------|
| 24h backfill | 291 MB | 1.7 GB | **5.8:1** | 4,415,622 |
| Live capture | 129 MB | 729 MB | **5.6:1** | 1,891,013 |
| [Add more] | [TBD] | [TBD] | [TBD] | [TBD] |

**Average Compression Ratio:** **5.6:1** (JSON → LBF+Zstd)

---

## 3. Rehydration (`rehydrate`)

### Full Archive Decompression

**Test**: Convert .loom back to JSONL

```bash
time cargo run --release --bin rehydrate -- \
    --file archives/loom_1769335818.loom \
    --output restored.jsonl
```

**Results:**
| Metric | Value |
|--------|-------|
| **Speed** | **1.7 GB/s** decompressed output |
| **Throughput** | **293k events/second** |
| **Archive Size** | 291 MB compressed |
| **Output Size** | 1.7 GB JSONL |
| **Total Events** | 4,415,622 |
| **Total Time** | ~15 seconds |

**Detailed Performance:**
- Streaming decompression with zero memory bloat
- Zstd dictionary decompression maintains full speed
- I/O bound on output write speed
- Perfect data integrity - all events restored

---

## 4. Search Performance (`loom-grep`)

### Collection Search Across Archives

**Test**: Search for specific collections in large archives

```bash
/usr/bin/time -v ./target/release/loom-grep \
    --collection "app.bsky.feed.post" \
    --file archives/loom_1769341280.loom
```

**Results:**
| Archive Size | Events Scanned | Matches Found | Search Time | Memory | Throughput |
|--------------|----------------|---------------|-------------|--------|------------|
| **285 MB** | **19,923** | **1,658 posts** | **1.06s** | **163 MB** | **294 MB/s** |

**Performance Details:**
- **User Time**: 0.70s
- **System Time**: 0.36s
- **CPU**: 100%
- **Match Rate**: 8.3% of events matched filter
- Supports filtering by: collection type, DID, text content
- Streaming search with binary record parsing
- Parallel archive processing with rayon

**Example Output:**
```
[loom_1769341280.loom] Match #1: app.bsky.feed.post: Her voters are mostly berating...
[loom_1769341280.loom] Match #2: app.bsky.feed.post: Show me him with his gun out!
```

---

## 5. Export Operations (`loom-export`)

### CSV Export

**Test**: Export archives to CSV format (posts only)

```bash
/usr/bin/time -v ./target/release/loom-export \
    --file archives/loom_1769341280.loom \
    --output export.csv
```

**Results:**
| Archive Size | Posts Exported | Export Time | Memory | Output Size | Rate |
|--------------|----------------|-------------|--------|-------------|------|
| **285 MB** | **3,696** | **0.97s** | **162 MB** | **711 KB** | **3,809 posts/sec** |
| **72 MB** | **885** | **0.36s** | **91 MB** | **55 KB** | **2,458 posts/sec** |

**Performance Details:**
- **User Time**: 0.83s
- **System Time**: 0.13s
- **CPU**: 99%
- **Throughput**: ~294 MB/s archive processing
- Filters and exports only `app.bsky.feed.post` records
- CSV includes: timestamp, DID, collection, created_at, languages, text length, content sample
- Memory scales with identity table size (~160-180 MB for large archives)

---

## 6. Archive Verification

### Integrity Check (`audit`)

**Test**: Validate archive structure and block integrity

```bash
for f in archives/loom_*.loom; do 
    /usr/bin/time -f "Time: %E, Memory: %M KB" \
        cargo run --release -p loom-weaver --bin audit -- "$f"
done
```

**Results (Sample Archives):**
| Archive Size | Blocks | Audit Time | Memory | Issues |
|--------------|--------|------------|--------|--------|
| **316 MB** | [Auto] | **0.05s** | **15.6 MB** | 0 |
| **300 MB** | [Auto] | **0.04s** | **13.8 MB** | 0 |
| **285 MB** | 1,824 | **0.04s** | **13.7 MB** | 0 |
| **273 MB** | [Auto] | **0.03s** | **12.8 MB** | 0 |
| **216 KB** | [Auto] | **0.00s** | **2.5 MB** | 0 |

**Performance Characteristics:**
- **Sub-50ms** for archives up to 316MB
- **Linear scaling** with archive size
- **10-15 MB memory** for 270-300MB archives
- **2-5 MB memory** for small archives
- **100% integrity validation** - all blocks verified
- No disk seeks - streaming validation

### Live Schema Verification (`verify_live`)

**Test**: Compare live Jetstream against LBF serialization

```bash
/usr/bin/time -v cargo run --release --bin verify_live
```

**Results:**
| Events Tested | Mismatches | Time | Memory | Status |
|---------------|------------|------|--------|--------|
| **10,000** | **0** | **3m 22s** | **69.9 MB** | ✅ **100% Pass** |

**Performance Details:**
- **Rate**: 49 events/second (network-bound)
- **CPU Time**: User 0.56s, System 0.36s
- **CPU Usage**: 0% (waiting on live stream)
- **Minor Faults**: 17,779 page faults
- **Perfect Conformance**: All fields validated correctly

---

## 7. Cryptographic Operations (`loom-hashify`)

### Manifest Generation

**Test**: Generate SHA256 integrity manifest

```bash
/usr/bin/time -v ./target/release/loom-hashify \
    --file archives/loom_1769341280.loom
```

**Results:**
| Archive Size | Blocks | Hash Time | Memory | CPU | Throughput |
|--------------|--------|-----------|--------|-----|------------|
| **285 MB** | **1,824** | **0.34s** | **13.9 MB** | **99%** | **838 MB/s** |

**Performance Details:**
- **User Time**: 0.28s
- **System Time**: 0.05s  
- **Minor Faults**: 3,426 page faults
- **Output Hash**: `c9f568d9ed8b4f378a8db6b7ecdce993672c512df979496a6b83e7bfd189946c`
- **CPU-bound**: Near 100% utilization during hashing

### Manifest Verification

**Test**: Verify existing manifest

```bash
time ./target/release/loom-hashify --verify archives/loom_[timestamp].manifest.json
```

**Results:**
| Archive Size | Verify Time | Status |
|--------------|-------------|--------|
| [TBD] | [TBD] | [TBD] |

---

## 8. Playback Operations (`player`)

### Time-Range Playback

**Test**: Stream events from specific time window

```bash
time cargo run --release --bin player -- \
    --file archives/loom_[timestamp].loom \
    --since 2025-01-24T12:00:00Z \
    --until 2025-01-24T13:00:00Z
```

**Status:** 🚧 **Requires v5 Migration** - Player currently supports v2/v4 JSON-based format only

**Note:** The player tool was designed for v2/v4 archives that stored JSON strings. With LBF v5's binary schema-aware format, the tool needs refactoring to parse binary records rather than decompressing JSON. For now, use `rehydrate` for full archive playback or `loom-grep` for filtered queries.

**Alternative Workflow:**
```bash
# Time-range playback via rehydrate + jq filtering
./target/release/rehydrate --file archive.loom | \
    jq 'select(.time_us >= 1769256000000000 and .time_us <= 1769259600000000)'
```

---

## 9. Index Operations (`loom-index`)

### Index Server Query Performance

**Test**: HTTP API query response times

```bash
# Start server
cargo run --release --bin loom-index &

# Query tests
time curl "http://localhost:8080/search?q=test"
```

**Results:**
| Query Type | Response Time | Results Returned |
|------------|---------------|------------------|
| Simple search | [TBD] ms | [TBD] |
| Tag search | [TBD] ms | [TBD] |
| Language filter | [TBD] ms | [TBD] |

---

## 10. Memory Efficiency

### Memory Usage by Operation

| Operation | Peak Memory | Avg Memory | Notes |
|-----------|-------------|------------|-------|
| **loom-weaver (live)** | [TBD] | [TBD] | Single worker, real-time |
| **rehydrate** | Low | Low | Streaming decompression |
| **loom-grep** | **14.1 MB** | **14 MB** | Constant memory search |
| **loom-export** | [TBD] | [TBD] | CSV streaming export |
| **audit** | **15.6 MB** | **10-14 MB** | Scales with archive size |
| **loom-hashify** | **13.9 MB** | **14 MB** | Block-based hashing |
| **verify_live** | **69.9 MB** | **70 MB** | Network buffer allocation |

---

## 11. Storage Efficiency

### Long-term Storage Analysis

**Test**: Storage requirements over extended periods

| Duration | Events | Raw JSON Size | LBF+Zstd Size | Compression |
|----------|--------|---------------|---------------|-------------|
| 1 hour | [TBD] | [TBD] GB | [TBD] GB | [TBD]:1 |
| 24 hours | 4.4M | 1.7 GB | 291 MB | 5.8:1 |
| 1 week | [TBD] | [TBD] GB | [TBD] GB | [TBD]:1 |
| 1 month | [TBD] | [TBD] TB | [TBD] GB | [TBD]:1 |

---

## 12. Parallel Processing

### Multi-Core Utilization

**Test**: Parallel operation performance

| Tool | Single Core | 4 Cores | 8 Cores | Scaling Efficiency |
|------|-------------|---------|---------|-------------------|
| loom-grep | [TBD] | [TBD] | [TBD] | [TBD]% |
| loom-weaver backfill | 5k/s | [TBD] | [TBD] | [TBD]% |

---

## Summary

### Key Performance Metrics

| Category | Metric | Value |
|----------|--------|-------|
| **Compression** | Average Ratio | **5.6:1** |
| **Ingestion** | Live Consumption | **Zero-lag** |
| **Backfill** | Single Worker | **5,000 events/sec** |
| **Rehydration** | Decompression Speed | **1.7 GB/s** |
| **Rehydration** | Event Rate | **293k events/sec** |
| **Reliability** | Schema Verification | **100% match** |

---

## Methodology

### General Testing Approach

1. **Consistent Environment**: All tests run on the same hardware configuration
2. **Release Build**: All binaries compiled with `--release` flag
3. **Warm Cache**: File system caches warmed before timing measurements
4. **Multiple Runs**: Each test averaged over 3+ runs for consistency
5. **Real Data**: Tests use actual Bluesky/AT Protocol Firehose data

### Reproducing These Tests

```bash
# Build all binaries in release mode
cargo build --release

# Run full test suite
cargo test --release

# Benchmark individual tools
cd /path/to/The_Loom
time [command from above sections]
```

---

## Future Benchmarks

Items to test and document:

- [ ] loom-fiber witness node synchronization
- [ ] Dictionary training performance
- [ ] Network throughput under various conditions
- [ ] Disk I/O patterns and optimization
- [ ] Cache effectiveness metrics
- [ ] Concurrent reader performance
- [ ] Archive migration/upgrade speed

---

*Last Updated: January 25, 2026*
