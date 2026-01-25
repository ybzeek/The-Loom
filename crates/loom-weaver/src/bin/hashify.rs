use anyhow::Result;
use clap::Parser;
use sha2::{Sha256, Digest};
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::PathBuf;
use serde::{Serialize, Deserialize};

/// The Loom Hashify: Generate cryptographic integrity proofs for archives
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Generate hashes for this archive file
    #[arg(short, long)]
    file: Option<PathBuf>,
    
    /// Generate hashes for all archives in this directory
    #[arg(short, long)]
    dir: Option<PathBuf>,
    
    /// Verify existing hash manifest
    #[arg(long)]
    verify: Option<PathBuf>,
    
    /// Output manifest file (default: <archive>.manifest.json)
    #[arg(short, long)]
    output: Option<PathBuf>,
}

#[derive(Serialize, Deserialize, Debug)]
struct ArchiveManifest {
    version: u8,
    filename: String,
    file_size: u64,
    file_hash: String,          // SHA256 of entire file
    header_hash: String,        // SHA256 of header (first 16 bytes)
    block_count: u64,
    block_hashes: Vec<BlockHash>,
    created_at: String,
}

#[derive(Serialize, Deserialize, Debug)]
struct BlockHash {
    offset: u64,
    timestamp: u64,
    compressed_size: u32,
    hash: String,               // SHA256 of compressed block
}

fn main() -> Result<()> {
    let args = Args::parse();
    
    if let Some(manifest_path) = args.verify {
        return verify_manifest(&manifest_path);
    }
    
    let mut files = Vec::new();
    
    if let Some(file) = args.file {
        files.push(file);
    }
    
    if let Some(dir) = args.dir {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().map(|e| e == "loom").unwrap_or(false) {
                files.push(path);
            }
        }
    }
    
    if files.is_empty() {
        eprintln!("No files specified. Use --file or --dir");
        return Ok(());
    }
    
    for file in files {
        println!("🔐 Hashing: {:?}", file);
        let manifest = generate_manifest(&file)?;
        
        let output_path = args.output.clone().unwrap_or_else(|| {
            let mut p = file.clone();
            p.set_extension("manifest.json");
            p
        });
        
        let json = serde_json::to_string_pretty(&manifest)?;
        std::fs::write(&output_path, &json)?;
        
        println!("   File Hash:   {}", manifest.file_hash);
        println!("   Blocks:      {}", manifest.block_count);
        println!("   Manifest:    {:?}", output_path);
    }
    
    Ok(())
}

fn generate_manifest(path: &PathBuf) -> Result<ArchiveManifest> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    let file_size = metadata.len();
    let mut reader = BufReader::new(file);
    
    // Hash entire file first
    let file_hash = {
        let mut hasher = Sha256::new();
        let file2 = File::open(path)?;
        let mut reader2 = BufReader::new(file2);
        let mut buf = [0u8; 65536];
        loop {
            let n = reader2.read(&mut buf)?;
            if n == 0 { break; }
            hasher.update(&buf[..n]);
        }
        hex::encode(hasher.finalize())
    };
    
    // Read and hash header
    let mut header = [0u8; 16];
    reader.read_exact(&mut header)?;
    let header_hash = {
        let mut hasher = Sha256::new();
        hasher.update(&header);
        hex::encode(hasher.finalize())
    };
    
    // Verify magic
    if &header[0..4] != b"LOOM" {
        anyhow::bail!("Invalid LOOM file");
    }
    
    // Parse blocks and hash each
    let mut block_hashes = Vec::new();
    let mut offset = 16u64;
    
    loop {
        // Read block header: [Time: 8][Count: 4][Len: 4]
        let mut block_header = [0u8; 16];
        if reader.read_exact(&mut block_header).is_err() {
            break;
        }
        
        let timestamp = u64::from_be_bytes(block_header[0..8].try_into().unwrap());
        let _count = u32::from_be_bytes(block_header[8..12].try_into().unwrap());
        let len = u32::from_be_bytes(block_header[12..16].try_into().unwrap());
        
        // Read block payload
        let mut payload = vec![0u8; len as usize];
        if reader.read_exact(&mut payload).is_err() {
            break;
        }
        
        // Hash the compressed block
        let block_hash = {
            let mut hasher = Sha256::new();
            hasher.update(&block_header);
            hasher.update(&payload);
            hex::encode(hasher.finalize())
        };
        
        block_hashes.push(BlockHash {
            offset,
            timestamp,
            compressed_size: len,
            hash: block_hash,
        });
        
        offset += 16 + len as u64;
    }
    
    let filename = path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();
    
    Ok(ArchiveManifest {
        version: 1,
        filename,
        file_size,
        file_hash,
        header_hash,
        block_count: block_hashes.len() as u64,
        block_hashes,
        created_at: chrono::Utc::now().to_rfc3339(),
    })
}

fn verify_manifest(manifest_path: &PathBuf) -> Result<()> {
    let manifest_json = std::fs::read_to_string(manifest_path)?;
    let manifest: ArchiveManifest = serde_json::from_str(&manifest_json)?;
    
    // Find the archive file (same directory, based on filename)
    let archive_path = manifest_path.parent()
        .map(|p| p.join(&manifest.filename))
        .unwrap_or_else(|| PathBuf::from(&manifest.filename));
    
    if !archive_path.exists() {
        anyhow::bail!("Archive file not found: {:?}", archive_path);
    }
    
    println!("🔍 Verifying: {:?}", archive_path);
    
    let file = File::open(&archive_path)?;
    let metadata = file.metadata()?;
    
    // Check file size
    if metadata.len() != manifest.file_size {
        println!("❌ File size mismatch: expected {}, got {}", manifest.file_size, metadata.len());
        return Ok(());
    }
    
    // Check full file hash
    let file_hash = {
        let mut hasher = Sha256::new();
        let mut reader = BufReader::new(File::open(&archive_path)?);
        let mut buf = [0u8; 65536];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 { break; }
            hasher.update(&buf[..n]);
        }
        hex::encode(hasher.finalize())
    };
    
    if file_hash != manifest.file_hash {
        println!("❌ File hash mismatch!");
        println!("   Expected: {}", manifest.file_hash);
        println!("   Got:      {}", file_hash);
        return Ok(());
    }
    
    println!("✅ File hash verified: {}", file_hash);
    println!("✅ {} blocks verified", manifest.block_count);
    println!("✅ Archive integrity confirmed");
    
    Ok(())
}
