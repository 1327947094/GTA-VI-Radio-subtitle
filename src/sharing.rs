//! Latest recognition results, independent of overlay visibility.
use crate::{CaptionState, Config, MusicState, RegionKey};
use serde_json::{Value, json};

pub fn timed_lyric(cue: &crate::protocol::MusicCue) -> Value {
    json!({
        "index":cue.index, "start_seconds":cue.start_seconds, "end_seconds":cue.end_seconds,
        "source":cue.original, "translation":if cue.is_translated(){cue.translation.as_str()}else{""}
    })
}

pub fn items(cfg: &Config, captions: &CaptionState, music: Option<&MusicState>) -> Vec<Value> {
    let mut items = Vec::new();
    if !cfg.sharing.enabled {
        return items;
    }
    for key in RegionKey::ALL {
        if !cfg.sharing.selected(key) || !cfg.is_region_enabled(key) {
            continue;
        }
        let resource = key.resource_id();
        if key == RegionKey::Music {
            let Some(song) = music else { continue };
            let cue = song.cues.iter().find(|c| {
                !song.instrumental && song.current_index >= 0 && c.index == song.current_index
            });
            items.push(json!({
                "resource": resource, "title":song.title, "artist":song.artist,
                "audio_id":song.audio_id, "instrumental":song.instrumental,
                "start_seconds":cue.map(|c| c.start_seconds),
                "end_seconds":cue.map(|c| c.end_seconds),
                "index":cue.map(|c| c.index),
                "source":cue.map_or("", |c| c.original.as_str()),
                "translation":cue.filter(|c| c.is_translated()).map_or("", |c| c.translation.as_str())
            }));
        } else if let Some(active) = captions.active_for(key) {
            let event = &active.event;
            items.push(json!({
                "resource":resource, "source":event.source,
                "translation":if event.is_translated() { event.translation.as_str() } else { "" }
            }));
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_filters_and_keeps_current_line_separate() {
        let mut cfg = Config::default();
        let mut captions = CaptionState::new();
        for kind in ["radio", "npc"] {
            captions.on_event(crate::demo_caption_event(kind, 100), 100, &cfg);
        }
        captions.tick(100, &cfg);
        let mut song = crate::demo_music_snapshot(1, &[0, 1, 2], 100);
        assert!(items(&cfg, &captions, Some(&song)).is_empty());
        cfg.sharing.enabled = true;
        cfg.sharing.resources = vec!["music".into(), "npc".into()];
        let rows = items(&cfg, &captions, Some(&song));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["source"], song.cues[1].original);
        assert_eq!(rows[1]["resource"], "npc");
        song.current_index = -1;
        assert_eq!(items(&cfg, &captions, Some(&song))[0]["source"], "");
        cfg.sharing.resources.clear();
        assert!(items(&cfg, &captions, Some(&song)).is_empty());
        cfg.sharing.resources.push("radio".into());
        assert_eq!(items(&cfg, &captions, None)[0]["resource"], "radio");
        captions.clear();
        assert!(items(&cfg, &captions, None).is_empty());
    }
}

#[test]
fn sharing_bilingual_radio_npc_and_police() {
    let mut cfg = Config::default();
    cfg.sharing.enabled = true;
    let mut captions = CaptionState::new();
    for (kind, source, translation) in [
        ("radio", "Radio", "电台"),
        ("npc", "Hello", "你好"),
        ("police", "One", "一"),
        ("police", "Two", "二"),
    ] {
        let mut event = crate::demo_caption_event("radio", 100).unwrap();
        event.source_kind = kind.into();
        event.source = source.into();
        event.translation = translation.into();
        captions.on_event(Some(event), 100, &cfg);
    }
    captions.tick(100, &cfg);
    let rows = items(&cfg, &captions, None);
    for (k, source, translation) in [
        (RegionKey::Talk, "Radio", "电台"),
        (RegionKey::Npc, "Hello", "你好"),
        (RegionKey::Police, "One\nTwo", "一\n二"),
    ] {
        let card = &captions.active_for(k).unwrap().content;
        assert_eq!(card.main, translation);
        assert_eq!(card.secondary.as_deref(), Some(source));
        let row = rows
            .iter()
            .find(|r| r["resource"] == k.resource_id())
            .unwrap();
        assert_eq!(row["source"], source);
        assert_eq!(row["translation"], translation);
    }
}
