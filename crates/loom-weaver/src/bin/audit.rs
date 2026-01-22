use anyhow::Result;
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::PathBuf;

#[derive(Parser, Debug)]
struct Args {
    file: PathBuf,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let file = File::open(&args.file)?;
    let len = file.metadata()?.len();
    let mut reader = BufReader::new(file);

    let mut first_ts = 0;
    let mut last_ts = 0;
    let mut events = 0;
    let mut payload_bytes = 0;

    // Read Magic
    let mut magic = [0u8; 16]; // Header is 16 bytes
    reader.read_exact(&mut magic)?;

    loop {
        // [Time 8][ID 4][Len 4]
        let mut header = [0u8; 16]; 
        if reader.read_exact(&mut header).is_err() { break; }
        
        let ts = u64::from_be_bytes(header[0..8].try_into().unwrap());
        // [8..12] is ID
        let size = u32::from_be_bytes(header[12..16].try_into().unwrap()) as usize;
        
        if first_ts == 0 { first_ts = ts; }
        last_ts = ts;
        events += 1;
        payload_bytes += size;

        // Skip payload
        if reader.seek_relative(size as i64).is_err() { break; }
    }

    let duration_micros = last_ts - first_ts;
    let duration_secs = duration_micros as f64 / 1_000_000.0;
    
    println!("File: {:?}", args.file);
    println!("Size: {} MB", len as f64 / 1_000_000.0);
    println!("Duration: {:.2} seconds", duration_secs);
    println!("Events: {}", events);
    
    if duration_secs > 0.0 {
        let mb_per_sec = (len as f64 / 1_000_000.0) / duration_secs;
        println!("Rate: {:.4} MB/s", mb_per_sec);
        println!("Projected: {:.2} GB/Day", mb_per_sec * 86400.0 / 1000.0);
    }

    Ok(())
}
