use loom_core::lbf::{self, Embed, External};
use std::convert::TryInto;
use std::io::Read;

fn main() {
    let mut buf = Vec::new();

    let embed = Embed::External(External {
        uri: "https://stream.place/pubtoons.com".to_string(),
        title: "CARTOON POWER HOUR".to_string(),
        description: "@pubtoons.com is 🔴LIVE on stream.place".to_string(),
        thumb: Some("bafkreih7miaybsdbrcnr4sshlek4po7hgcj56sanixdwfu56cnplpebmgq".to_string()),
    });

    // Write
    lbf::pack_actor_status(
        1234, // Author
        5678, // Time
        "self",
        "app.bsky.actor.status#live",
        Some(10), // Dur
        Some(&embed),
        &mut buf
    );

    println!("Packed bytes: {}", buf.len());
    println!("Bytes: {:?}", buf);

    // Read (Simulating audit.rs)
    let data = buf.as_slice();
    let mut i = 0;

    // Header (Type=13, Author=4, Time=8) -> 13 bytes
    // In audit, header is consumed before switch
    let type_byte = data[i]; i += 1;
    let author = u32::from_be_bytes(data[i..i+4].try_into().unwrap()); i += 4;
    let time = u64::from_be_bytes(data[i..i+8].try_into().unwrap()); i += 8;
    
    println!("Read Header: Type={} Author={} Time={}", type_byte, author, time);

    match type_byte {
        13 => {
                 if i + 1 > data.len() { panic!("Truncated Status RKey Len"); }
                 let rlen = data[i] as usize; i += 1;
                 if i + rlen > data.len() { panic!("Truncated Status RKey"); }
                 let rkey = std::str::from_utf8(&data[i..i+rlen]).unwrap_or("BAD_UTF8");
                 i += rlen;
                 println!("Read Rkey: {}", rkey);
                 
                 // Status (u16 len)
                 if i + 2 > data.len() { panic!("Truncated Status Text Len"); }
                 let slen = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize; i += 2;
                 if i + slen > data.len() { panic!("Truncated Status Text"); }
                 let status = std::str::from_utf8(&data[i..i+slen]).unwrap_or("BAD_UTF8");
                 i += slen;
                 println!("Read Status: {}, Len: {}", status, slen);
                 
                 if i + 4 > data.len() { panic!("Truncated Status Duration"); }
                 let dur = i32::from_be_bytes(data[i..i+4].try_into().unwrap());
                 i += 4;
                 println!("Read Duration: {}", dur);
                 
                 if i + 1 > data.len() { panic!("Truncated Status Embed Flag"); }
                 let embed_type = data[i];
                 println!("Read EmbedType: {}", embed_type);

                 if embed_type != 0 {
                    let mut cursor_mut = i;
                    skip_embed(data, &mut cursor_mut).unwrap();
                    i = cursor_mut;
                 } else {
                    i += 1;
                 }
        },
        _ => panic!("Wrong type"),
    }

    if i == data.len() {
        println!("SUCCESS: Consumed exact bytes.");
    } else {
        println!("FAILURE: Consumed {} bytes, expected {}", i, data.len());
    }
}

fn skip_embed(data: &[u8], cursor: &mut usize) -> Result<(), String> {
    if *cursor + 1 > data.len() { return Err("Truncated Embed Type".to_string()); }
    let etype = data[*cursor];
    *cursor += 1;
    
    match etype {
        3 => { // External
            if *cursor + 2 > data.len() { return Err("Truncated Ext URI".to_string()); }
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
            println!("Wait, URI Len: {}", l);
            *cursor += 2 + l;

            if *cursor + 2 > data.len() { return Err("Truncated Ext Title".to_string()); }
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
             println!("Wait, Title Len: {}", l);
            *cursor += 2 + l;

            if *cursor + 2 > data.len() { return Err("Truncated Ext Desc".to_string()); }
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
             println!("Wait, Desc Len: {}", l);
            *cursor += 2 + l;

             if *cursor + 2 > data.len() { return Err("Truncated Ext Thumb".to_string()); }
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
             println!("Wait, Thumb Len: {}", l);
            *cursor += 2 + l;
        },
        _ => return Err(format!("Unknown embed type {}", etype)),
    }
    Ok(())
}
