use std::fs::File;
use std::io::Write;
use loom_core::compression::DictionaryHelper;

fn main() -> anyhow::Result<()> {
    println!("Generating test.loom...");
    
    // 1. Prepare Data
    let mut buffer = Vec::new();
    
    // Create 100 Post records
    for i in 0..100 {
        // RecordType::Post = 2
        buffer.push(2);
        
        // AuthorID = 42
        buffer.extend_from_slice(&42u32.to_be_bytes());
        // Time = 1000 + i
        buffer.extend_from_slice(&(1000u64 + i as u64).to_be_bytes());
        
        // Flags: Facets(2) | Langs(8) = 10 (0x0A)
        buffer.push(0x0A);
        
        // RKey: "abc{i}"
        let rkey = format!("abc{}", i);
        buffer.push(rkey.len() as u8);
        buffer.extend_from_slice(rkey.as_bytes());
        
        // Text: "hello #cats"
        let text = "hello #cats";
        buffer.extend_from_slice(&(text.len() as u16).to_be_bytes());
        buffer.extend_from_slice(text.as_bytes());
        
        // Facets (Flag 0x02)
        // Count = 1
        buffer.push(1);
        // Start(0), End(0) - dummy values, parser just skips 4 bytes
        buffer.extend_from_slice(&0u16.to_be_bytes());
        buffer.extend_from_slice(&0u16.to_be_bytes());
        // Type = 2 (Tag)
        buffer.push(2);
        // Tag "cats"
        let tag = "cats";
        buffer.push(tag.len() as u8);
        buffer.extend_from_slice(tag.as_bytes());
        
        // Langs (Flag 0x08)
        // Count = 1
        buffer.push(1);
        let lang = "en";
        buffer.push(lang.len() as u8);
        buffer.extend_from_slice(lang.as_bytes());
    }
    
    // 2. Load Dictionary 1
    let dict_helper = DictionaryHelper::new("dictionaries");
    let dict_data = dict_helper.load(1)?;
    println!("Loaded dictionary of size: {}", dict_data.len());
    
    // 3. Compress data
    let mut compressor = zstd::bulk::Compressor::with_dictionary(1, &dict_data)?;
    let compressed_block = compressor.compress(&buffer)?;
    println!("Buffered {} bytes -> Compressed {} bytes", buffer.len(), compressed_block.len());
    
    // 4. Write File
    let mut file = File::create("archives/test.loom")?;
    
    // Header
    file.write_all(b"LOOM")?;
    // Version 2
    file.write_all(&2u16.to_be_bytes())?;
    // Dict ID 1
    file.write_all(&1u32.to_be_bytes())?;
    // Padding (6 bytes)
    file.write_all(&[0u8; 6])?;
    
    // Block Header
    // Time (8)
    file.write_all(&1000u64.to_be_bytes())?;
    // Count (4) - 100 records
    file.write_all(&100u32.to_be_bytes())?;
    // Len (4)
    file.write_all(&(compressed_block.len() as u32).to_be_bytes())?;
    
    // Payload
    file.write_all(&compressed_block)?;
    
    println!("Written archives/test.loom");
    Ok(())
}
