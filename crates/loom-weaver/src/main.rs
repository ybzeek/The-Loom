use anyhow::{Result, Context};
use futures_util::StreamExt;
use tokio_tungstenite::{connect_async, tungstenite::protocol::Message};
use tracing::{info, error, warn};
use url::Url;
use std::time::{Instant, Duration};
use humansize::{format_size, DECIMAL};
use loom_core::lbf::{Embed, Image, External, Video};
use loom_core::compression::DictionaryHelper; 
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::sync::atomic::{AtomicBool, Ordering};
use clap::Parser;
use serde::Deserialize;

// Import our Shuttle (The Recorder)
mod shuttle;
mod shuttle_v5;
mod shuttle_v6;
use shuttle_v6::ShuttleV6;
mod records;
use records::*;

const JETSTREAM_BASE_URL: &str = "wss://jetstream2.us-east.bsky.network/subscribe?compress=true";

#[derive(Deserialize)]
struct JetstreamEvent<'a> {
    #[serde(default)]
    time_us: u64,
    #[serde(borrow)]
    did: Option<&'a str>,
    #[serde(borrow)]
    commit: Option<JetstreamCommit<'a>>,
}

#[derive(Deserialize)]
struct JetstreamCommit<'a> {
    #[serde(borrow)]
    collection: &'a str,
    #[serde(borrow)]
    operation: &'a str,
    #[serde(borrow)]
    rkey: &'a str,
    #[serde(borrow)]
    record: &'a serde_json::value::RawValue, 
}

/// A per-archive local ID resolver
/// 
/// Assigns sequential IDs (0, 1, 2...) to DIDs within the current archive.
struct LocalResolver {
    did_to_id: HashMap<String, u32>,
    next_id: u32,
}

impl LocalResolver {
    fn new() -> Self {
        Self {
            did_to_id: HashMap::new(),
            next_id: 0,
        }
    }

    fn resolve(&mut self, did: &str) -> u32 {
        if let Some(&id) = self.did_to_id.get(did) {
            return id;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.did_to_id.insert(did.to_string(), id);
        id
    }
}

#[derive(Parser, Debug, Clone)]
#[command(author, version, about, long_about = None)]
struct Args {
    #[arg(short, long)]
    backfill_start: Option<String>,
    #[arg(long)]
    backfill_end: Option<String>,
    #[arg(long, default_value_t = 1)]
    concurrency: u32,
    #[arg(long)]
    exclude_likes: bool,
    #[arg(long)]
    exclude_follows: bool,
    #[arg(long)]
    collection: Vec<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")); 
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let args = Args::parse();
    
    let start_micros = if let Some(ts) = &args.backfill_start {
        let dt = chrono::DateTime::parse_from_rfc3339(&format!("{ts}Z"))
            .or_else(|_| chrono::DateTime::parse_from_rfc3339(ts))
            .context("Invalid 'backfill-start' format")?;
        Some(dt.timestamp_micros())
    } else { None };

    let end_micros = if let Some(ts) = &args.backfill_end {
        let dt = chrono::DateTime::parse_from_rfc3339(&format!("{ts}Z"))
            .or_else(|_| chrono::DateTime::parse_from_rfc3339(ts))
            .context("Invalid 'backfill-end' format")?;
        Some(dt.timestamp_micros())
    } else { None };

    info!("🧵 loom-weaver: The Recorder is starting...");
    if args.concurrency > 1 {
        info!("🚀 Turbo Mode: Using {} parallel workers", args.concurrency);
    }
    
    // Setup graceful shutdown signal handler
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let shutdown_flag_clone = shutdown_flag.clone();
    
    tokio::spawn(async move {
        match tokio::signal::ctrl_c().await {
            Ok(()) => {
                warn!("🛑 Received Ctrl+C, initiating graceful shutdown...");
                shutdown_flag_clone.store(true, Ordering::SeqCst);
            },
            Err(err) => {
                error!("Unable to listen for shutdown signal: {}", err);
            },
        }
    });
    
    // 1. Compression Dictionary Manager (for zstd, NOT identity)
    let dict_mgr = DictionaryHelper::new("dictionaries");
    let mut current_dict_id = dict_mgr.get_latest_id();
    if current_dict_id == 0 {
        info!("⚠️ No existing dictionaries found. Using Dict 1.");
        current_dict_id = 1;
    }
    info!("📚 Using Compression Dictionary ID: {}", current_dict_id);

    let zstd_dict_data = dict_mgr.load(current_dict_id)
        .context("Failed to load compression dictionary")?;
    
    // Shared State for Workers
    let zstd_state = Arc::new(RwLock::new((current_dict_id, zstd_dict_data.clone())));

    // 2. Initialize the v6 Shuttle (Self-Contained Archives with Local IDs)
    info!("💾 Initializing Shuttle v6 (Local Identity Tables)...");
    let shuttle = ShuttleV6::new("archives", current_dict_id)?;

    // Channel for aggregating writes: (batch_count, compressed_payload, timestamp, dids_in_batch)
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(u32, Vec<u8>, u64, Vec<String>)>(500000);

    // Spawn Workers
    for i in 0..args.concurrency {
        let worker_tx = tx.clone();
        let zstd_state_ref = zstd_state.clone();
        let w_args = args.clone();
        let w_start = start_micros;
        let w_end = end_micros;
        let worker_shutdown = shutdown_flag.clone();
        
        tokio::spawn(async move {
            let mut current_cursor = w_start;
            let mut backoff = Duration::from_secs(1);
            let mut batch_buffer: Vec<u8> = Vec::with_capacity(512 * 1024);

            loop {
                // Construct URL
                let mut url_str = JETSTREAM_BASE_URL.to_string();
                if w_args.concurrency > 1 {
                    let icon = if url_str.contains('?') { "&" } else { "?" };
                    url_str = format!("{}{}{}", url_str, icon, format!("partitions={}/{}", i+1, w_args.concurrency));
                }
                if let Some(s) = current_cursor {
                     let icon = if url_str.contains('?') { "&" } else { "?" };
                     url_str = format!("{}{}{}", url_str, icon, format!("cursor={}", s));
                } else if let Some(s) = w_start {
                     let icon = if url_str.contains('?') { "&" } else { "?" };
                     url_str = format!("{}{}{}", url_str, icon, format!("cursor={}", s));
                }
                for col in &w_args.collection {
                    let icon = if url_str.contains('?') { "&" } else { "?" };
                    url_str = format!("{}{}{}", url_str, icon, format!("wantedCollections={}", col));
                }

                // Load Initial Compressor
                let (mut current_id, mut dict_data) = {
                    let guard = zstd_state_ref.read().unwrap();
                    (guard.0, guard.1.clone())
                };

                let mut compressor = zstd::bulk::Compressor::with_dictionary(1, &dict_data).unwrap();
                let mut decompressor = zstd::bulk::Decompressor::with_dictionary(&dict_data).unwrap();

                let mut batch_count = 0;
                let mut batch_start_ts = 0;
                let mut last_flush = Instant::now();
                batch_buffer.clear();
                let mut resolver = LocalResolver::new();
                
                // Track DIDs for self-contained archives
                let mut batch_dids: Vec<String> = Vec::with_capacity(10000);
                
                // Flag to exit worker when shutdown or end time reached
                let mut should_exit = false;

                info!("[Worker {}] Connecting to: {}", i+1, url_str);
                
                match connect_async(Url::parse(&url_str).unwrap()).await {
                    Ok((ws_stream, _)) => {
                        info!("[Worker {}] Connected!", i+1);
                        backoff = Duration::from_secs(1); 

                        let (_, mut read) = ws_stream.split();

                        while let Some(msg) = read.next().await {
                            // Check for shutdown signal
                            if worker_shutdown.load(Ordering::SeqCst) {
                                info!("[Worker {}] Shutdown signal received, flushing final batch...", i+1);
                                if batch_count > 0 {
                                    let compressed = compressor.compress(&batch_buffer).unwrap_or_default();
                                    let _ = worker_tx.send((batch_count, compressed, batch_start_ts, batch_dids.clone())).await;
                                }
                                should_exit = true;
                                break;
                            }
                            
                            // Check for Dictionary Rotation
                            {
                                if let Ok(guard) = zstd_state_ref.try_read() {
                                    if guard.0 != current_id {
                                        info!("[Worker {}] Hot-swapping Dictionary {} -> {}", i+1, current_id, guard.0);
                                        current_id = guard.0;
                                        dict_data = guard.1.clone();
                                        compressor = zstd::bulk::Compressor::with_dictionary(1, &dict_data).unwrap();
                                        decompressor = zstd::bulk::Decompressor::with_dictionary(&dict_data).unwrap();
                                    }
                                }
                            }

                            match msg {
                                Ok(Message::Binary(bin)) => {
                                 if let Ok(json_buffer) = decompressor.decompress(&bin, 2 * 1024 * 1024) {
                                     if let Ok(event) = serde_json::from_slice::<JetstreamEvent>(&json_buffer) {
                                         let time_us = event.time_us;
                                         current_cursor = Some(time_us as i64);
                                         
                                         if let Some(end) = w_end {
                                             if time_us as i64 > end {
                                                 info!("[Worker {}] Reached end time, stopping backfill...", i+1);
                                                 if batch_count > 0 {
                                                     let compressed = compressor.compress(&batch_buffer).unwrap_or_default();
                                                     let _ = worker_tx.send((batch_count, compressed, batch_start_ts, batch_dids.clone())).await;
                                                 }
                                                 should_exit = true;
                                                 break;
                                             }
                                         }
                                         
                                         // Process event with DID
                                         if let Some(did) = event.did {
                                             let id = resolver.resolve(did);
                                             // Track author DID for self-contained archives
                                             batch_dids.push(did.to_string());
                                                  
                                                  let (collection, op, commit_ref) = if let Some(c) = &event.commit {
                                                      (Some(c.collection), Some(c.operation), Some(c))
                                                  } else { (None, None, None) };
                                                  
                                                  if let Some(col) = collection {
                                                      if w_args.exclude_likes && col == "app.bsky.feed.like" { continue; }
                                                      if w_args.exclude_follows && col == "app.bsky.graph.follow" { continue; }
                                                  }

                                                  match (collection, op) {
                                                  (Some("app.bsky.feed.like"), Some("create")) => {
                                                      let raw = &commit_ref.unwrap().record;
                                                      if let Ok(record) = serde_json::from_str::<Like>(raw.get()) {
                                                          let rkey = record.subject.uri.rsplit('/').next().unwrap_or("");
                                                          if let Some(target_did) = record.subject.uri.split('/').nth(2) {
                                                              let tid = resolver.resolve(target_did);
                                                              batch_dids.push(target_did.to_string());
                                                              loom_core::lbf::pack_like(id, time_us, tid, &record.subject.cid, rkey, &mut batch_buffer);
                                                              batch_count += 1;
                                                          }
                                                      }
                                                  },
                                                  (Some("app.bsky.feed.repost"), Some("create")) => {
                                                      let raw = &commit_ref.unwrap().record;
                                                      if let Ok(record) = serde_json::from_str::<Repost>(raw.get()) {
                                                          let rkey = record.subject.uri.rsplit('/').next().unwrap_or("");
                                                          if let Some(target_did) = record.subject.uri.split('/').nth(2) {
                                                              let tid = resolver.resolve(target_did);
                                                              batch_dids.push(target_did.to_string());
                                                              loom_core::lbf::pack_pointer(loom_core::lbf::RecordType::Repost, id, time_us, tid, &record.subject.cid, rkey, &mut batch_buffer);
                                                              batch_count += 1;
                                                          }
                                                      }
                                                  },
                                                  (Some("app.bsky.graph.follow"), Some("create")) => {
                                                      let raw = &commit_ref.unwrap().record;
                                                      if let Ok(record) = serde_json::from_str::<Follow>(raw.get()) {
                                                          let tid = resolver.resolve(&record.subject);
                                                          batch_dids.push(record.subject.clone());
                                                          loom_core::lbf::pack_graph(loom_core::lbf::RecordType::Follow, id, time_us, tid, &mut batch_buffer);
                                                          batch_count += 1;
                                                      }
                                                  },
                                                  (Some("app.bsky.graph.block"), Some("create")) => {
                                                        let raw = &commit_ref.unwrap().record;
                                                        if let Ok(record) = serde_json::from_str::<Block>(raw.get()) {
                                                            let tid = resolver.resolve(&record.subject);
                                                            batch_dids.push(record.subject.clone());
                                                            loom_core::lbf::pack_graph(loom_core::lbf::RecordType::Block, id, time_us, tid, &mut batch_buffer);
                                                            batch_count += 1;
                                                        }
                                                  },
                                                  (Some("app.bsky.feed.generator"), Some("create") | Some("update")) => {
                                                        let raw = &commit_ref.unwrap().record;
                                                        if let Ok(record) = serde_json::from_str::<FeedGenerator>(raw.get()) {
                                                            let rkey = commit_ref.unwrap().rkey;
                                                            let avatar_link = record.avatar.as_ref().map(|b| b.ref_link.link.as_str());
                                                            loom_core::lbf::pack_feed_generator(
                                                                id, time_us, rkey, 
                                                                &record.did, &record.display_name, 
                                                                record.description.as_deref(), 
                                                                avatar_link, &record.created_at, &mut batch_buffer
                                                            );
                                                            batch_count += 1;
                                                        }
                                                  },
                                                  (Some("app.bsky.graph.listblock"), Some("create")) => {
                                                        let raw = &commit_ref.unwrap().record;
                                                        if let Ok(record) = serde_json::from_str::<GraphListBlock>(raw.get()) {
                                                            let rkey = commit_ref.unwrap().rkey;
                                                            loom_core::lbf::pack_graph_list_block(
                                                                id, time_us, rkey, &record.subject, &mut batch_buffer
                                                            );
                                                            batch_count += 1;
                                                        }
                                                  },
                                                  (Some("app.bsky.actor.status"), Some("create") | Some("update")) => {
                                                        let raw = &commit_ref.unwrap().record;
                                                        if let Ok(record) = serde_json::from_str::<ActorStatus>(raw.get()) {
                                                            let rkey = commit_ref.unwrap().rkey;
                                                            let embed = if let Some(e_val) = &record.embed {
                                                                parse_embed(e_val, &mut resolver)
                                                            } else { None };
                                                            
                                                            loom_core::lbf::pack_actor_status(
                                                                id, time_us, rkey, &record.status, 
                                                                record.duration_minutes, embed.as_ref(), &mut batch_buffer
                                                            );
                                                            batch_count += 1;
                                                        }
                                                  },
                                                  (Some("chat.bsky.actor.declaration"), Some("create") | Some("update")) => {
                                                        let raw = &commit_ref.unwrap().record;
                                                        if let Ok(record) = serde_json::from_str::<ChatDeclaration>(raw.get()) {
                                                            let rkey = commit_ref.unwrap().rkey;
                                                            loom_core::lbf::pack_chat_declaration(
                                                                id, time_us, rkey, &record.allow_incoming, &mut batch_buffer
                                                            );
                                                            batch_count += 1;
                                                        }
                                                  },
                                                  (Some(col), Some("delete")) => {
                                                      if let Some(c) = commit_ref {
                                                          loom_core::lbf::pack_delete(id, time_us, col, c.rkey, &mut batch_buffer);
                                                          batch_count += 1;
                                                      }
                                                  },
                                                  (Some("app.bsky.actor.profile"), op) if matches!(op, Some("create") | Some("update")) => {
                                                      let raw = &commit_ref.unwrap().record;
                                                      if let Ok(record) = serde_json::from_str::<Profile>(raw.get()) {
                                                          let avatar = record.avatar.as_ref().map(|b| b.ref_link.link.as_str());
                                                          let banner = record.banner.as_ref().map(|b| b.ref_link.link.as_str());
                                                          let labels: Option<Vec<String>> = record.labels.map(|l| l.values.into_iter().map(|v| v.val).collect());
                                                          let joined_via = record.joined_via.as_deref();
                                                          let created_at = record.created_at.as_deref();
                                                          loom_core::lbf::pack_profile(id, time_us, record.display_name.as_deref(), record.description.as_deref(), avatar, banner, labels.as_deref(), joined_via, created_at, &mut batch_buffer);
                                                          batch_count += 1;
                                                      }
                                                  },
                                                  (Some("app.bsky.feed.postgate"), op) if matches!(op, Some("create") | Some("update")) => {
                                                      let raw = &commit_ref.unwrap().record;
                                                      if let Ok(record) = serde_json::from_str::<PostGate>(raw.get()) {
                                                          let detached = record.detached_embedding_uris.unwrap_or_default();
                                                          loom_core::lbf::pack_post_gate(id, time_us, &record.post, &detached, &mut batch_buffer);
                                                          batch_count += 1;
                                                      }
                                                  },
                                                  (Some("app.bsky.graph.listitem"), op) if matches!(op, Some("create") | Some("update")) => {
                                                      let raw = &commit_ref.unwrap().record;
                                                      if let Ok(record) = serde_json::from_str::<ListItem>(raw.get()) {
                                                          let subject_id = resolver.resolve(&record.subject);
                                                          batch_dids.push(record.subject.clone());
                                                          let rkey = if let Some(c) = commit_ref { c.rkey } else { "" };
                                                          loom_core::lbf::pack_list_item(id, time_us, &record.list, subject_id, rkey, &mut batch_buffer);
                                                          batch_count += 1;
                                                      }
                                                  },
                                                  (Some("app.bsky.feed.post"), op) if matches!(op, Some("create") | Some("update")) => {
                                                      let raw = &commit_ref.unwrap().record;
                                                      if let Ok(record) = serde_json::from_str::<Post>(raw.get()) {
                                                          let mut is_complex = false;
                                                          let mut parsed_embed = None;
                                                          if let Some(embed_val) = &record.embed {
                                                              parsed_embed = parse_embed(embed_val, &mut resolver);
                                                              if parsed_embed.is_none() { is_complex = true; }
                                                          }

                                                          let mut facets_list = Vec::new();
                                                          if !is_complex {
                                                              if let Some(facets) = &record.facets {
                                                                  for f_obj in facets {
                                                                      let start = f_obj.index.byte_start;
                                                                      let end = f_obj.index.byte_end;
                                                                      for feat in &f_obj.features {
                                                                          let ftype = feat.get("$type").and_then(|s| s.as_str()).unwrap_or("");
                                                                          match ftype {
                                                                              "app.bsky.richtext.facet#mention" => {
                                                                                  if let Some(m_did) = feat.get("did").and_then(|s| s.as_str()) {
                                                                                      let m_id = resolver.resolve(m_did);
                                                                                      batch_dids.push(m_did.to_string());
                                                                                      facets_list.push(loom_core::lbf::Facet { start, end, content: loom_core::lbf::FacetType::Mention(m_id) });
                                                                                  }
                                                                              },
                                                                              "app.bsky.richtext.facet#link" => {
                                                                                  if let Some(uri) = feat.get("uri").and_then(|s| s.as_str()) {
                                                                                      facets_list.push(loom_core::lbf::Facet { start, end, content: loom_core::lbf::FacetType::Link(uri.to_string()) });
                                                                                  }
                                                                              },
                                                                               "app.bsky.richtext.facet#tag" => {
                                                                                  if let Some(tag) = feat.get("tag").and_then(|s| s.as_str()) {
                                                                                      facets_list.push(loom_core::lbf::Facet { start, end, content: loom_core::lbf::FacetType::Tag(tag.to_string()) });
                                                                                  }
                                                                              },
                                                                              _ => { is_complex = true; } 
                                                                          }
                                                                      }
                                                                  }
                                                              }
                                                          }
                                                          
                                                          if is_complex {
                                                              loom_core::lbf::pack_json(id, time_us, raw.get().as_bytes(), &mut batch_buffer);
                                                              batch_count += 1;
                                                          } else {
                                                              let post_rkey = if let Some(c) = commit_ref { c.rkey } else { "" };
                                                              let reply = if let Some(reply_obj) = &record.reply {
                                                                  Some((reply_obj.root.cid.as_str(), reply_obj.parent.cid.as_str()))
                                                              } else { None };
                                                              let langs = record.langs.as_deref();
                                                              let labels: Option<Vec<String>> = record.labels.map(|l| l.values.into_iter().map(|v| v.val).collect());
                                                              let tags = record.tags.as_deref();
                                                              loom_core::lbf::pack_post(id, time_us, post_rkey, &record.text, reply, Some(&facets_list), parsed_embed.as_ref(), langs, labels.as_deref(), tags, &mut batch_buffer);
                                                              batch_count += 1;
                                                          }
                                                      } else {
                                                          loom_core::lbf::pack_json(id, time_us, raw.get().as_bytes(), &mut batch_buffer);
                                                          batch_count += 1;
                                                      }
                                                  },
                                                  (Some("app.bsky.feed.threadgate"), op) if matches!(op, Some("create") | Some("update")) => {
                                                      let raw = &commit_ref.unwrap().record;
                                                      if let Ok(record) = serde_json::from_str::<ThreadGate>(raw.get()) {
                                                          let rkey = record.post.rsplit('/').next().unwrap_or("");
                                                          loom_core::lbf::pack_thread_gate(id, time_us, rkey, &mut batch_buffer);
                                                          batch_count += 1;
                                                      }
                                                  },
                                                  _ => {
                                                      if let Some(c) = commit_ref {
                                                          let raw_rec = c.record.get();
                                                          let json_str = format!(r#"{{"collection":"{}","rkey":"{}","op":"{}","record":{}}}"#, c.collection, c.rkey, c.operation, raw_rec);
                                                          loom_core::lbf::pack_json(id, time_us, json_str.as_bytes(), &mut batch_buffer);
                                                          batch_count += 1;
                                                      }
                                                  }
                                              };

                                              if batch_count == 1 { batch_start_ts = time_us; }

                                              if batch_buffer.len() >= 256 * 1024 || last_flush.elapsed().as_secs() >= 1 {
                                                  if let Ok(compressed_blob) = compressor.compress(&batch_buffer) {
                                                      let dids_snapshot = std::mem::take(&mut batch_dids);
                                                      if let Err(_) = worker_tx.send((batch_count as u32, compressed_blob, batch_start_ts, dids_snapshot)).await { return; }
                                                  }
                                                  batch_buffer.clear();
                                                  batch_count = 0;
                                                  last_flush = Instant::now();
                                              }
                                         }
                                     }
                                 }
                             }
                            _ => {} 
                        }
                    }
                    info!("[Worker {}] Stream ended. Reconnecting in {:?}...", i+1, backoff);
                    tokio::time::sleep(backoff).await;
                    backoff = std::cmp::min(backoff * 2, Duration::from_secs(60));
                }
                Err(e) => {
                    error!("[Worker {}] Connection Failed: {}. Retrying in {:?}...", i+1, e, backoff);
                    tokio::time::sleep(backoff).await;
                    backoff = std::cmp::min(backoff * 2, Duration::from_secs(60));
                }
            } // End match connect
            
            // Check if we should exit (shutdown or reached end time)
            if should_exit {
                info!("[Worker {}] Exiting worker task", i+1);
                return;
            }
        } // End loop
        });
    }

    drop(tx);

    let mut count = 0; // Total Events
    let mut batch_counter = 0; 
    let mut last_tick = Instant::now();
    let mut bytes_total = 0;
    let mut last_count = 0;
    let mut latest_ts: i64 = 0;
    
    // TRAINING LOGIC
    let mut bytes_since_train = 0;
    let train_threshold = 10 * 1024 * 1024 * 1024; // 10 GB
    let mut sample_buffer: Vec<Vec<u8>> = Vec::with_capacity(1000); 
    let mut sample_bytes = 0;

    let start_micros_val = start_micros;
    let end_micros_val = end_micros;

    // Helper to decompress for sampling
    let mut sampling_decompressor = zstd::bulk::Decompressor::with_dictionary(&zstd_dict_data).unwrap();
    let mut sampling_dict_id = current_dict_id;

    loop {
        // Check for shutdown signal
        if shutdown_flag.load(Ordering::SeqCst) {
            warn!("🛑 Shutdown signal received in main loop, finalizing...");
            break;
        }

        // Use timeout to allow periodic shutdown checks
        let batch_result = tokio::time::timeout(
            Duration::from_millis(100),
            rx.recv()
        ).await;

        let (event_count, blob, ts, batch_dids) = match batch_result {
            Ok(Some(batch)) => batch,
            Ok(None) => {
                // Channel closed (all workers done)
                break;
            }
            Err(_) => {
                // Timeout - check shutdown flag again
                continue;
            }
        };
        
        // Sampling for Next Training
        // We need raw data to train a dictionary. Since 'blob' is compressed, we must decompress it.
        // We only do this for 1% of batches to avoid CPU overhead.
        if sample_bytes < 10 * 1024 * 1024 {
             if (batch_counter % 100) == 0 { 
                 // Ensure decompressor is up to date
                 if sampling_dict_id != current_dict_id {
                     // If the main loop has rotated, but we haven't updated our local decompressor
                     // In single-threaded conceptual model this is fine, but strictly:
                     // The 'current_dict_id' variable in this scope IS the authoritative one.
                     // It only changes when WE change it below.
                 }
                 
                 // Decompress and Append
                 if let Ok(raw_batch) = sampling_decompressor.decompress(&blob, 10 * 1024 * 1024) {
                     // Cap sample buffer size strictly
                     if sample_bytes + raw_batch.len() <= 10 * 1024 * 1024 {
                         sample_bytes += raw_batch.len();
                         sample_buffer.push(raw_batch);
                     }
                 }
             }
        }
        
        bytes_since_train += blob.len() as u64;

        // Trigger Rotation Logic
        if bytes_since_train > train_threshold && sample_bytes > 1024 * 1024 { // at least 1MB
             info!("🎓 Training New Dictionary on {} of samples...", format_size(sample_bytes as u64, DECIMAL));
             
             // Move heavy lifting to a blocking thread to avoid stalling the async runtime
             let samples = std::mem::take(&mut sample_buffer);
             sample_bytes = 0;
             let dict_mgr_clone = DictionaryHelper::new("dictionaries"); // Cheap clone (pathbuf)
             
             // Train in background
             let next_id = current_dict_id + 1;
             
             let handle = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                 // Train 110KB dictionary
                 let new_dict = zstd::dict::from_samples(&samples, 110 * 1024)?;
                 dict_mgr_clone.save(next_id, &new_dict)?;
                 Ok(new_dict)
             }).await?;

             match handle {
                 Ok(new_dict_data) => {
                     info!("🎉 Training Complete. Swapping to Dict ID: {}", next_id);
                     
                     // 1. Update In-Memory State for Workers
                     {
                         let mut guard = zstd_state.write().unwrap();
                         *guard = (next_id, new_dict_data.clone());
                     }
                     
                     // 2. Notify Shuttle (Disk Rotation)
                     shuttle.set_dictionary(next_id);
                     
                     // 3. Update Local State
                     current_dict_id = next_id;
                     sampling_decompressor = zstd::bulk::Decompressor::with_dictionary(&new_dict_data).unwrap();
                     sampling_dict_id = next_id;
                     
                     bytes_since_train = 0;
                 },
                 Err(e) => {
                     error!("❌ Dictionary Training Failed: {}", e);
                     // Retry later
                     bytes_since_train = 0; // Reset counter anyway to avoid spamming attempts
                 }
             }
        }

        shuttle.write_batch(&blob, batch_dids, ts)?;
        count += event_count as usize;
        batch_counter += 1;
        bytes_total += blob.len() as u64;

        if ts as i64 > latest_ts { latest_ts = ts as i64; }

        if batch_counter % 100 == 0 {
             let now = Instant::now();
             if now.duration_since(last_tick) >= Duration::from_secs(1) {
                 let elapsed = now.duration_since(last_tick).as_secs_f64();
                 let ops = (count - last_count) as f64 / elapsed;
                 
                 let event_time = std::time::UNIX_EPOCH + std::time::Duration::from_micros(ts);
                 let lag = std::time::SystemTime::now().duration_since(event_time).unwrap_or(std::time::Duration::ZERO);
                 let lag_s = lag.as_secs();
                 let lag_fmt = if lag_s > 3600 { format!("{}h", lag_s / 3600) } else if lag_s > 60 { format!("{}m", lag_s / 60) } else { format!("{}s", lag_s) };

                 let progress_str = if let (Some(start), Some(end)) = (start_micros_val, end_micros_val) {
                     if latest_ts > start {
                         let total_duration = (end - start) as f64;
                         let done_duration = (latest_ts - start) as f64;
                         let percent = (done_duration / total_duration * 100.0).clamp(0.0, 100.0);
                         format!(" | {}%", format!("{:.2}", percent))
                     } else { " | 0%".to_string() }
                 } else { "".to_string() };

                 info!("🔥 Speed: {:.0} ev/s | Vol: {} | Lag: {} | Total: {}{}", ops, format_size(bytes_total, DECIMAL), lag_fmt, count, progress_str);
                 shuttle.flush()?;
                 last_tick = now;
                 last_count = count;
             }
        }
    }

    info!("✅ Backfill Complete. Total Events: {}", count);
    
    info!("💾 Finalizing archive...");
    
    // Shutdown shuttle to trigger finalization of current archive
    shuttle.shutdown()?;

    Ok(())
}

fn parse_embed(
    embed_json: &serde_json::Value,
    resolver: &mut LocalResolver
) -> Option<Embed> {
    let type_str = embed_json.get("$type").and_then(|t| t.as_str())?;
    
    match type_str {
        "app.bsky.embed.images" => {
            if let Some(imgs) = embed_json.get("images").and_then(|i| i.as_array()) {
                let mut image_list = Vec::new();
                for img in imgs {
                    let alt = img.get("alt").and_then(|s| s.as_str()).unwrap_or("").to_string();
                    let link = img.get("image").and_then(|b| b.get("ref")).and_then(|r| r.get("$link")).and_then(|s| s.as_str()).unwrap_or("").to_string();
                    if link.is_empty() { continue; } 

                    let aspect = if let Some(asp) = img.get("aspectRatio") {
                         let w = asp.get("width").and_then(|n| n.as_u64()).map(|n| n as u16);
                         let h = asp.get("height").and_then(|n| n.as_u64()).map(|n| n as u16);
                         if let (Some(w), Some(h)) = (w, h) { Some((w, h)) } else { None }
                    } else { None };
                    image_list.push(Image { alt, link, aspect });
                }
                if image_list.is_empty() { return None; }
                return Some(Embed::Images(image_list));
            }
        },
        "app.bsky.embed.external" => {
             if let Some(ext) = embed_json.get("external") {
                 let uri = ext.get("uri").and_then(|s| s.as_str()).unwrap_or("").to_string();
                 let title = ext.get("title").and_then(|s| s.as_str()).unwrap_or("").to_string();
                 let desc = ext.get("description").and_then(|s| s.as_str()).unwrap_or("").to_string();
                 let thumb = ext.get("thumb").and_then(|b| b.get("ref")).and_then(|r| r.get("$link")).and_then(|s| s.as_str()).map(|s| s.to_string());
                 return Some(Embed::External(External { uri, title, description: desc, thumb }));
             }
        },
        "app.bsky.embed.record" => {
             if let Some(rec) = embed_json.get("record") {
                 let cid = rec.get("cid").and_then(|s| s.as_str()).unwrap_or("").to_string();
                 let uri = rec.get("uri").and_then(|s| s.as_str()).unwrap_or("");
                 if !cid.is_empty() && !uri.is_empty() {
                     let parts: Vec<&str> = uri.split('/').collect();
                     if parts.len() >= 5 {
                         let target_id = resolver.resolve(parts[2]);
                         let col_str = parts[3];
                         let rkey = parts[4].to_string();
                         let col_id = loom_core::lbf::collection_to_u8(col_str);
                         
                         return Some(Embed::Quote(target_id, col_id, cid, rkey));
                     }
                 }
             }
        },
        "app.bsky.embed.recordWithMedia" => {
             if let (Some(m), Some(r)) = (embed_json.get("media"), embed_json.get("record")) {
                 if let (Some(media), Some(record)) = (parse_embed(m, resolver), parse_embed(r, resolver)) {
                     return Some(Embed::RecordWithMedia(Box::new(media), Box::new(record)));
                 }
             }
        },
        "app.bsky.embed.video" => {
             if let Some(blob) = embed_json.get("video") {
                 let link = blob.get("ref").and_then(|r| r.get("$link")).and_then(|s| s.as_str()).unwrap_or("").to_string();
                 if link.is_empty() { return None; }
                 
                 let aspect = if let Some(asp) = embed_json.get("aspectRatio") {
                     let w = asp.get("width").and_then(|n| n.as_u64()).map(|n| n as u16);
                     let h = asp.get("height").and_then(|n| n.as_u64()).map(|n| n as u16);
                     if let (Some(w), Some(h)) = (w, h) { Some((w, h)) } else { None }
                 } else { None };
                 let alt = embed_json.get("alt").and_then(|s| s.as_str()).map(|s| s.to_string());
                 return Some(Embed::Video(Video { link, aspect, alt }));
             }
        },
        _ => {}
    }
    None
}

