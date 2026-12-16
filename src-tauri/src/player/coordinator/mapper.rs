use serde_json::Value;

use super::super::model::Track;

fn strip_em_tags(text: &str) -> String {
    text.replace("<em>", "")
        .replace("</em>", "")
        .replace("<EM>", "")
        .replace("</EM>", "")
        .trim()
        .to_string()
}

pub(super) fn extract_tracks_from_kugou_value(res: &Value) -> Vec<Track> {
    let mut raw_items: Vec<&Value> = Vec::new();
    let data = res.get("data").unwrap_or(res);

    if let Some(arr) = data.as_array() {
        for elem in arr {
            if let Some(songs) = elem.get("songs").and_then(|v| v.as_array()) {
                raw_items.extend(songs.iter());
            } else if elem.get("hash").is_some()
                || elem.get("FileHash").is_some()
                || elem.get("audio_info").is_some()
            {
                raw_items.push(elem);
            }
        }
    } else if let Some(arr) = data
        .get("song_list")
        .or_else(|| data.get("songlist"))
        .or_else(|| data.get("songs"))
        .or_else(|| data.get("list"))
        .or_else(|| data.get("info"))
        .and_then(|v| v.as_array())
    {
        raw_items.extend(arr.iter());
    }

    let mut out = Vec::new();
    for item in raw_items {
        let hash = item
            .get("hash")
            .or_else(|| item.get("FileHash"))
            .or_else(|| item.get("320hash"))
            .or_else(|| item.get("hash_320"))
            .or_else(|| item.get("hashflac"))
            .or_else(|| item.get("audio_info").and_then(|a| a.get("hash")))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if hash.is_empty() {
            continue;
        }

        let mut name = strip_em_tags(
            item.get("ori_audio_name")
                .or_else(|| item.get("songname"))
                .or_else(|| item.get("SongName"))
                .or_else(|| item.get("OriSongName"))
                .or_else(|| item.get("audio_name"))
                .or_else(|| item.get("name"))
                .or_else(|| item.get("filename"))
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        );

        let mut singer = strip_em_tags(
            item.get("author_name")
                .or_else(|| item.get("SingerName"))
                .or_else(|| item.get("singername"))
                .or_else(|| item.get("singer"))
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        );

        if singer.is_empty() {
            if let Some(arr) = item
                .get("singerinfo")
                .or_else(|| item.get("Singers"))
                .and_then(|v| v.as_array())
            {
                let joined: Vec<String> = arr
                    .iter()
                    .filter_map(|s| s.get("name").and_then(|v| v.as_str()))
                    .map(strip_em_tags)
                    .filter(|s| !s.is_empty())
                    .collect();
                if !joined.is_empty() {
                    singer = joined.join(" / ");
                }
            }
        }

        if singer.is_empty() {
            if let Some((left, right)) = name.split_once(" - ") {
                singer = left.trim().to_string();
                name = right.trim().to_string();
            }
        }

        let album_id = item
            .get("album_id")
            .or_else(|| item.get("AlbumID"))
            .and_then(|v| match v {
                Value::String(s) if !s.is_empty() => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            });

        let album_audio_id = item
            .get("album_audio_id")
            .or_else(|| item.get("mixsongid"))
            .or_else(|| item.get("MixSongID"))
            .and_then(|v| match v {
                Value::Number(n) => n.as_i64(),
                Value::String(s) => s.parse::<i64>().ok(),
                _ => None,
            });

        let raw_dur = item
            .get("time_length")
            .or_else(|| item.get("duration"))
            .or_else(|| item.get("timelen"))
            .or_else(|| item.get("time"))
            .and_then(|v| match v {
                Value::Number(n) => n.as_u64(),
                Value::String(s) => s.parse::<u64>().ok(),
                _ => None,
            })
            .unwrap_or(200);
        let duration = if raw_dur > 1500 {
            (raw_dur / 1000) as u32
        } else {
            raw_dur as u32
        };

        let cover_url = item
            .get("sizable_cover")
            .or_else(|| item.get("trans_param").and_then(|tp| tp.get("union_cover")))
            .or_else(|| item.get("album_img"))
            .or_else(|| item.get("imgurl"))
            .or_else(|| item.get("cover"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.replace("{size}", "100").replace("http://", "https://"));

        let fileid = item
            .get("fileid")
            .or_else(|| item.get("FileId"))
            .or_else(|| item.get("file_id"))
            .and_then(|v| match v {
                Value::Number(n) => n.as_i64(),
                Value::String(s) => s.parse::<i64>().ok(),
                _ => None,
            });

        out.push(Track {
            hash,
            name: if name.is_empty() {
                "未知曲目".to_string()
            } else {
                name
            },
            singer: if singer.is_empty() {
                "未知歌手".to_string()
            } else {
                singer
            },
            album_id,
            album_audio_id,
            duration: duration.max(1),
            cover_url,
            fileid,
        });
    }
    out
}

