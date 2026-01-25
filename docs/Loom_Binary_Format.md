# Loom Binary Format (LBF) - Specification v5

**Loom Binary Format (LBF)** is a dense, schema-aware binary serialization format tailored for Social Graph data. It sacrifices "self-description" (field names) for raw density.

## File Structure (v5)

```
┌─────────────────────────────────────┐
│ Header (16 bytes)                   │
├─────────────────────────────────────┤
│ Shuttle 1: [Time][Count][Len][Zstd] │
│ Shuttle 2: ...                      │
│ ...                                 │
├─────────────────────────────────────┤
│ Identity Table (Zstd compressed)    │
├─────────────────────────────────────┤
│ Footer (16 bytes)                   │
└─────────────────────────────────────┘
```

### Header (16 bytes)
```
[0-3]   Magic: "LOOM" (4 bytes)
[4-5]   Version: u16 BE (5)
[6-7]   Flags: u16 BE (0x0001 = HAS_IDENTITY_TABLE)
[8-11]  DictID: u32 BE (compression dictionary ID)
[12-15] Reserved: 4 bytes (zeros)
```

### Footer (16 bytes)
```
[0-7]   Identity Table Offset: u64 BE
[8-11]  Identity Table Length: u32 BE (compressed size)
[12-15] Checksum: u32 BE (CRC32 of compressed table)
```

### Identity Table
Embedded at end of file, contains all DIDs referenced in this archive:
```
[Count: u32 BE]
For each entry:
  [ID: u32 BE]
  [DID Length: u16 BE]
  [DID: UTF-8 bytes]
```
Compressed with Zstd level 19. Typical compression: ~9% of raw size.

---

## Hierarchy
1.  **File**: Header + Shuttles + Identity Table + Footer
2.  **Shuttle**: A Zstd-Compressed Block (using a pre-trained dictionary).
3.  **Payload**: A sequence of **Records**.

## Record Structure

Every record begins with a standard header:
```
[Type: u8] [AuthorID: u32] [Timestamp: u64] ... [Body]
```

### Record Types

| ID | Type | Description |
| :--- | :--- | :--- |
| `0` | `Json` | Fallback for unknown schemas or parse failures. |
| `1` | `Like` | A social "like". |
| `2` | `Post` | A text post. |
| `3` | `Follow` | A graph edge (Follow). |
| `4` | `Repost` | A repost/share. |
| `5` | `Block` | A block event. |
| `6` | `Delete` | A deletion tombstone. |
| `7` | `ThreadGate` | Thread interaction rules. |
| `8` | `Profile` | User profile update. |
| `9` | `PostGate` | Post interaction rules. |
| `10` | `ListItem` | Adding a user to a list. |
| `11` | `FeedGenerator` | Custom feed algorithm registration. |
| `12` | `GraphListBlock` | Blocking an entire list. |
| `13` | `ActorStatus` | User status (e.g., "Live Streaming"). |
| `14` | `ChatDeclaration` | DM privacy settings. |

---

## Detailed Schemas (v5)

### 1. `Post` (Type 2)
The most complex record type.
```
[Flags: u8]
[Rkey Len: u8] [Rkey: Bytes]
[Text Len: u16] [Text: Bytes]
[Optional Fields based on Flags...]
```

**Flags Bitmask:**
*   `0x01`: **Reply** -> `[RootCID Len: u8][RootCID][ParentCID Len: u8][ParentCID]`
*   `0x02`: **Facets** -> `[Count: u8]` followed by `Face` structs.
*   `0x04`: **Embed** -> `[EmbedType: u8]` followed by Embed body.
*   `0x08`: **Langs** -> `[Count: u8]` list of strings.
*   `0x10`: **Labels** -> `[Count: u8]` list of Self-Labels.
*   `0x20`: **Tags** -> `[Count: u8]` list of Hashtags.

### 2. `Like` (Type 1) & `Repost` (Type 4)
Pointer records that reference another object.
```
[TargetAuthorID: u32]
[SubjectCID Len: u16] [SubjectCID: Bytes]
[SubjectRkey Len: u16] [SubjectRkey: Bytes]
```

### 3. `Follow` (Type 3) & `Block` (Type 5)
Pure graph edges.
```
[TargetAuthorID: u32]
```

### 4. `Profile` (Type 8)
Update to user profile metadata.
```
[Flags: u8]
[DisplayName Len: u16] [Bytes]
[Description Len: u16] [Bytes]
[AvatarCID Len: u16] [Bytes]
[BannerCID Len: u16] [Bytes]
[Optional: Labels, JoinedVia, CreatedAt based on Flags]
```

### 5. `Delete` (Type 6)
Deletion marker.
```
[CollectionID: u8]
[Rkey Len: u8] [Rkey: Bytes]
```
Mappping of Collection ID:
*   1: Like
*   2: Post
*   3: Follow
...

### 6. `ThreadGate` (Type 7)
Interaction rules for a thread (who can reply).
```
[PostRKey Len: u8] [PostRKey: Bytes]
```

### 7. `PostGate` (Type 9)
Interaction rules for a specific post (detached quotes, etc).
```
[PostURI Len: u16] [PostURI: Bytes]
[DetachedCount: u8]
[List of Detached URIs: [Len: u16][Bytes] ... ]
```

### 8. `Json` (Type 0)
Fallback for generic data.
```
[Length: u32] [JSON Data: Bytes]
```

---

## Extended Schemas (v4.1)

### 9. `ListItem` (Type 10)
Adding a user to a moderation/curation list.
```
[ListURI Len: u16] [ListURI: Bytes]
[SubjectAuthorID: u32]
[Rkey Len: u8] [Rkey: Bytes]
```

### 10. `FeedGenerator` (Type 11)
Registration of a custom feed algorithm.
```
[Rkey Len: u8] [Rkey: Bytes]
[DID Len: u8] [DID: Bytes]
[DisplayName Len: u8] [DisplayName: Bytes]
[Description Len: u16] [Description: Bytes]
[HasAvatar: u8] (0 or 1)
  [If 1: AvatarCID Len: u8] [AvatarCID: Bytes]
[CreatedAt Len: u8] [CreatedAt: Bytes]
```

### 11. `GraphListBlock` (Type 12)
Blocking an entire list (all members).
```
[Rkey Len: u8] [Rkey: Bytes]
[SubjectURI Len: u16] [SubjectURI: Bytes]
```

### 12. `ActorStatus` (Type 13)
Ephemeral user status (Live streaming, Away, etc).
```
[Rkey Len: u8] [Rkey: Bytes]
[Status Len: u16] [Status: Bytes]
[DurationMinutes: i32] (-1 if unset)
[EmbedType: u8] (0 if none, else Embed body follows)
```
*Note: Status strings follow the pattern `app.bsky.actor.status#live`, `app.bsky.actor.status#away`, etc.*

### 13. `ChatDeclaration` (Type 14)
DM/Chat privacy settings.
```
[Rkey Len: u8] [Rkey: Bytes]
[AllowIncoming: u8]
```
**AllowIncoming Values:**
*   `1`: "all" - Anyone can DM
*   `2`: "following" - Only people you follow
*   `3`: "none" - DMs disabled

---

## Embed Types (Shared)

Embeds are nested structures used in Posts and ActorStatus.

| ID | Type | Description |
| :--- | :--- | :--- |
| `0` | None | No embed present. |
| `1` | Quote | Quote-post of another record. |
| `2` | Images | Up to 4 images with alt text. |
| `3` | External | Link card (URL, title, description, thumbnail). |
| `4` | RecordWithMedia | Quote + Images/Video combined. |
| `5` | Video | Video with aspect ratio and alt text. |

### Embed: Quote (Type 1)
```
[TargetAuthorID: u32]
[CollectionID: u8]
[CID Len: u16] [CID: Bytes]
[Rkey Len: u16] [Rkey: Bytes]
```

### Embed: Images (Type 2)
```
[Count: u8]
[For each image:]
  [Alt Len: u16] [Alt: Bytes]
  [Link Len: u16] [Link: Bytes]
  [Width: u16] [Height: u16]
```

### Embed: External (Type 3)
```
[URI Len: u16] [URI: Bytes]
[Title Len: u16] [Title: Bytes]
[Description Len: u16] [Description: Bytes]
[Thumb Len: u16] [Thumb: Bytes]
```

### Embed: RecordWithMedia (Type 4)
```
[Embed: Quote]
[Embed: Images or Video]
```

### Embed: Video (Type 5)
```
[Link Len: u16] [Link: Bytes]
[Width: u16] [Height: u16]
[Alt Len: u16] [Alt: Bytes]
```

---

## Collection ID Mapping (for Delete records)

| ID | Collection |
| :--- | :--- |
| `1` | `app.bsky.feed.like` |
| `2` | `app.bsky.feed.post` |
| `3` | `app.bsky.graph.follow` |
| `4` | `app.bsky.feed.repost` |
| `5` | `app.bsky.graph.block` |
| `6` | `app.bsky.graph.list` |
| `7` | `app.bsky.graph.listitem` |
| `8` | `app.bsky.actor.profile` |
| `9` | `app.bsky.feed.threadgate` |
| `10` | `app.bsky.graph.listblock` |
| `11` | `app.bsky.feed.postgate` |
| `12` | `app.bsky.feed.generator` |
| `13` | `app.bsky.labeler.service` |
