use anyhow::{Result};
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::PathBuf;

/// The Loom Printing Press: Convert binary archives to readable HTML
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// The .loom file to print
    #[arg(short, long)]
    file: PathBuf,

    /// Output HTML file (defaults to stdout if not specified)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Limit number of events to print
    #[arg(long, default_value = "1000")]
    limit: usize,
}

fn main() -> Result<()> {
    let args = Args::parse();
    
    // Load ZSTD dictionary if available for speed
    let zstd_dict_data = std::fs::read("zstd_dictionary").unwrap_or_default();
    
    let path = args.file;
    if !path.exists() {
        eprintln!("Error: File not found: {:?}", path);
        return Ok(());
    }

    let file = File::open(&path)?;
    let mut reader = BufReader::new(file);

    // Setup Output
    let mut writer: Box<dyn Write> = if let Some(out_path) = args.output {
        Box::new(File::create(out_path)?)
    } else {
        Box::new(std::io::stdout())
    };
    
    writeln!(writer, "<html><body><h1>Loom Dump</h1><ul>")?;

    // Parse Loom File Header
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic)?;
    if &magic != b"LOOM" {
        anyhow::bail!("Not a LOOM file");
    }
    
    // Skip version (u16) + Reserved (10)
    let mut version = [0u8; 2];
    reader.read_exact(&mut version)?;
    let mut reserved = [0u8; 10];
    reader.read_exact(&mut reserved)?;

    let mut processed = 0;
    
    // Read Records
    loop {
        // [Timestamp u64] [LoomID u32] [Length u32] [Payload...]
        let mut ts_bytes = [0u8; 8];
        if reader.read_exact(&mut ts_bytes).is_err() { break; }
        
        // Skip ID (4)
        let mut id_bytes = [0u8; 4];
        reader.read_exact(&mut id_bytes)?;
        let _id = u32::from_be_bytes(id_bytes);
        
        let mut len_bytes = [0u8; 4];
        reader.read_exact(&mut len_bytes)?;
        let len = u32::from_be_bytes(len_bytes) as usize;
        
        let mut payload = vec![0u8; len];
        reader.read_exact(&mut payload)?;
        
        // Decompress
        let mut decoder = zstd::stream::Decoder::with_dictionary(std::io::Cursor::new(&payload), &zstd_dict_data)?;
        let mut decompressed = Vec::new();
        decoder.read_to_end(&mut decompressed)?;
        
        // Parse LBF Batch
        let mut cursor = std::io::Cursor::new(decompressed);
        while cursor.position() < cursor.get_ref().len() as u64 {
            let mut type_byte = [0u8; 1];
            if cursor.read_exact(&mut type_byte).is_err() { break; }
            
            // Assume rest is parseable based on type
            // Like: [Type: 1][Author: 4][Time: 8][CID Len: 2][CID: N][Rkey Len: 2][Rkey: N]
            // Json: [Type: 0][Author: 4][Time: 8][Len: 4][Bytes...] 
            
            // Generic Header for both
            let mut auth_bytes = [0u8; 4];
            cursor.read_exact(&mut auth_bytes)?;
            let auth_id = u32::from_be_bytes(auth_bytes);
            
            let mut time_bytes = [0u8; 8];
            cursor.read_exact(&mut time_bytes)?;
            let _time = u64::from_be_bytes(time_bytes);
             
            match type_byte[0] {
                1 | 4 => { // Like | Repost
                    // NEW: Target Author ID
                    let mut target_b = [0u8; 4];
                    cursor.read_exact(&mut target_b)?;
                    let target_id = u32::from_be_bytes(target_b);

                    let mut cid_len_b = [0u8; 2];
                    cursor.read_exact(&mut cid_len_b)?;
                    let cid_len = u16::from_be_bytes(cid_len_b) as usize;
                    let mut cid = vec![0u8; cid_len];
                    cursor.read_exact(&mut cid)?;
                    
                    let mut rkey_len_b = [0u8; 2];
                    cursor.read_exact(&mut rkey_len_b)?;
                    let rkey_len = u16::from_be_bytes(rkey_len_b) as usize;
                    let mut rkey = vec![0u8; rkey_len];
                    cursor.read_exact(&mut rkey)?;
                    
                    let label = if type_byte[0] == 1 { "LIKE" } else { "REPOST" };
                    writeln!(writer, "<li>[{}] User#{} ref User#{} {} (Key: {})</li>", 
                        label,
                        auth_id, target_id, String::from_utf8_lossy(&cid), String::from_utf8_lossy(&rkey))?;
                },
                3 | 5 => { // Follow | Block
                    let mut target_b = [0u8; 4];
                    cursor.read_exact(&mut target_b)?;
                    let target_id = u32::from_be_bytes(target_b);
                    
                    let label = if type_byte[0] == 3 { "FOLLOW" } else { "BLOCK" };
                    writeln!(writer, "<li>[{}] User#{} -> User#{}</li>", label, auth_id, target_id)?;
                },
                2 => { // Post
                    let mut flags = [0u8; 1];
                    cursor.read_exact(&mut flags)?;
                    
                    // NEW: Post Rkey
                    let mut rkey_len_b = [0u8; 1];
                    cursor.read_exact(&mut rkey_len_b)?;
                    let mut post_rkey = vec![0u8; rkey_len_b[0] as usize];
                    cursor.read_exact(&mut post_rkey)?;

                    let mut text_len_b = [0u8; 2];
                    cursor.read_exact(&mut text_len_b)?;
                    let text_len = u16::from_be_bytes(text_len_b) as usize;
                    let mut text_bytes = vec![0u8; text_len];
                    cursor.read_exact(&mut text_bytes)?;
                    let text = String::from_utf8_lossy(&text_bytes);
                    
                    let mut extra = String::new();
                    if (flags[0] & 0x01) != 0 {
                        // Has Reply
                        let mut r_len_b = [0u8; 1];
                        cursor.read_exact(&mut r_len_b)?;
                        let mut root_b = vec![0u8; r_len_b[0] as usize];
                        cursor.read_exact(&mut root_b)?;
                        
                        let mut p_len_b = [0u8; 1];
                        cursor.read_exact(&mut p_len_b)?;
                        let mut parent_b = vec![0u8; p_len_b[0] as usize];
                        cursor.read_exact(&mut parent_b)?;
                        extra = format!(" (Replying to {})", String::from_utf8_lossy(&parent_b));
                    }
                    
                    writeln!(writer, "<li>[POST] User#{}: [{}] {}{}</li>", auth_id, String::from_utf8_lossy(&post_rkey), text, extra)?;
                },
                0 | _ => { // Json
                    let mut jlen_b = [0u8; 4];
                    cursor.read_exact(&mut jlen_b)?;
                    let jlen = u32::from_be_bytes(jlen_b) as usize;
                    let mut jdata = vec![0u8; jlen];
                    cursor.read_exact(&mut jdata)?;
                    
                    writeln!(writer, "<li>[JSON] User#{} : {}</li>", 
                        auth_id, String::from_utf8_lossy(&jdata).chars().take(100).collect::<String>())?;
                }
            }
            
            processed += 1;
            if processed >= args.limit {
                break;
            }
        }
        if processed >= args.limit { break; }
    }
    
    writeln!(writer, "</ul></body></html>")?;
    Ok(())
}
