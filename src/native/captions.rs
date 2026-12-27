use super::{catalog::Catalog, *};
#[derive(Debug, Clone, Serialize)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub source: String,
    pub translation: String,
    pub speaker: String,
}
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Placement {
    pub topic: String,
    pub number: usize,
    pub role: String,
    pub voice: String,
}
#[derive(Deserialize)]
struct Document {
    version: u32,
    resource_id: String,
    audio_revision: String,
    topics: Vec<Topic>,
    clips: HashMap<String, Clip>,
}
#[derive(Deserialize)]
struct Topic {
    id: String,
    slots: Vec<Slot>,
}
#[derive(Deserialize)]
struct Slot {
    number: usize,
    role: String,
    contexts: Vec<String>,
}
#[derive(Deserialize)]
struct Clip {
    context: String,
    voice: String,
    acoustic_id: String,
}
type Locations = HashMap<String, Vec<Placement>>;
fn locations(doc: Document, revision: &str) -> Result<Locations> {
    if doc.version != 1 || doc.resource_id != "npc" || doc.audio_revision != revision {
        return Err("NPC conversation resource mismatch".into());
    }
    let mut contexts: HashMap<&str, Vec<(&str, usize, &str)>> = HashMap::new();
    for topic in &doc.topics {
        for (i, s) in topic.slots.iter().enumerate() {
            if s.number != i + 1 {
                return Err("invalid NPC slot order".into());
            }
            for context in &s.contexts {
                contexts
                    .entry(context)
                    .or_default()
                    .push((&topic.id, s.number, &s.role))
            }
        }
    }
    let mut out = Locations::new();
    for (id, clip) in &doc.clips {
        if !doc.clips.contains_key(&clip.acoustic_id) {
            return Err("unknown NPC acoustic alias".into());
        }
        let Some(slots) = contexts.get(clip.context.as_str()) else {
            continue;
        };
        for &(topic, number, role) in slots {
            let p = Placement {
                topic: topic.into(),
                number,
                role: role.into(),
                voice: clip.voice.clone(),
            };
            for key in [id, &clip.acoustic_id] {
                let rows = out.entry(key.clone()).or_default();
                if !rows.contains(&p) {
                    rows.push(p.clone())
                }
                if id == &clip.acoustic_id {
                    break;
                }
            }
        }
    }
    Ok(out)
}
#[derive(Default)]
pub(super) struct Captions {
    db: Option<Catalog>,
    placements: Locations,
    cached: Option<(String, Vec<Cue>)>,
    last: Option<(u64, f64, Vec<Placement>)>,
}
impl Captions {
    pub fn cached(&self, id: &str) -> &[Cue] {
        self.cached
            .as_ref()
            .filter(|(key, _)| key == id)
            .map_or(&[], |(_, rows)| rows.as_slice())
    }
    pub fn open(
        root: &Path,
        id: &str,
        subtitles: Option<serde_json::Value>,
        conversations: Option<PathBuf>,
        index: &Index,
    ) -> Result<Self> {
        let mut result = Self::default();
        if let Some(v) = subtitles {
            let path = v
                .as_str()
                .or_else(|| v["zh-Hans"].as_str())
                .or_else(|| v["default"].as_str())
                .ok_or("missing subtitle path")?;
            let db = Catalog::read(&root.join(path))?;
            if db.revision(id)? != index.revision(id)? {
                return Err("subtitle audio revision mismatch".into());
            }
            result.db = Some(db)
        }
        if id == "npc"
            && let Some(path) = conversations
        {
            result.placements = locations(
                serde_json::from_reader(std::io::BufReader::new(File::open(root.join(path))?))?,
                &index.revision(id)?,
            )?;
        }
        Ok(result)
    }
    pub fn reset(&mut self) {
        self.last = None;
        self.cached = None
    }
    fn associate(&mut self, id: &str, line: &Timeline, now: f64) -> Option<Placement> {
        let possible = self.placements.get(id)?;
        if self
            .last
            .as_ref()
            .is_none_or(|(rev, _, _)| *rev != line.revision)
        {
            let mut choices = possible.clone();
            // Only narrow a confirmed clip to the next slot of a recent topic.
            // Never synthesize an unheard line from the catalog.
            if let Some((_, end, prev)) = &self.last
                && now <= end + 3.
            {
                let next: Vec<_> = choices
                    .iter()
                    .filter(|p| {
                        prev.iter().any(|q| {
                            q.topic == p.topic
                                && p.number == q.number + 1
                                && (q.role != p.role || q.voice == p.voice)
                        })
                    })
                    .cloned()
                    .collect();
                if !next.is_empty() {
                    choices = next
                }
            }
            self.last = Some((
                line.revision,
                line.source_end.unwrap_or(line.expires),
                choices,
            ));
        }
        let (_, deadline, choices) = self.last.as_mut()?;
        *deadline = line.source_end.unwrap_or(line.expires);
        (choices.len() == 1).then(|| choices[0].clone())
    }
    pub fn current(&mut self, line: &Timeline, now: f64) -> Result<(Vec<Cue>, Option<Placement>)> {
        let Some(m) = &line.support else {
            return Ok((vec![], None));
        };
        if line.state != State::Locked
            || now >= line.expires
            || line.source_end.is_some_and(|end| now >= end)
        {
            return Ok((vec![], None));
        }
        let id = &m.candidate.audio_id;
        let placement = self.associate(id, line, now);
        let Some(db) = &self.db else {
            return Ok((vec![], placement));
        };
        if self.cached.as_ref().is_none_or(|(key, _)| key != id) {
            self.cached = Some((id.clone(), db.cues(id)?))
        }
        let pos = line.position + (now - line.stamp);
        let rows = &self.cached.as_ref().unwrap().1;
        let active = rows
            .iter()
            .take_while(|r| r.start <= pos)
            .filter(|r| pos < r.end)
            .cloned()
            .collect();
        Ok((active, placement))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ambiguity_needs_a_recent_predecessor_and_reset_forgets_it() {
        let doc:Document=serde_json::from_value(serde_json::json!({
 "version":1,"resource_id":"npc","audio_revision":"test",
 "topics":[{"id":"a","slots":[{"number":1,"role":"A","contexts":["start"]},{"number":2,"role":"B","contexts":["reply"]}]},{"id":"b","slots":[{"number":1,"role":"A","contexts":["other"]}]}],
 "clips":{"1":{"context":"start","voice":"a","acoustic_id":"1"},"2":{"context":"reply","voice":"b","acoustic_id":"2"},"3":{"context":"other","voice":"c","acoustic_id":"2"}}
 })).unwrap();
        let mut cap = Captions {
            placements: locations(doc, "test").unwrap(),
            ..Default::default()
        };
        let mut line = Timeline {
            revision: 1,
            source_end: Some(2.),
            ..Default::default()
        };
        assert_eq!(cap.associate("1", &line, 1.).unwrap().number, 1);
        line.revision = 2;
        assert_eq!(cap.associate("2", &line, 3.).unwrap().number, 2);
        cap.reset();
        assert!(cap.associate("2", &line, 3.).is_none());
        line.revision = 3;
        cap.associate("1", &line, 1.);
        line.revision = 4;
        assert!(cap.associate("2", &line, 6.).is_none());
    }
}
