//! Rust-only (no C# counterpart): grouping of similar faces.
//!
//! Incremental and deterministic: a face joins the person with the nearest sample, or starts a new unnamed person.
//! What the user assigned by hand never changes. Only embeddings of the same model are compared.

use serde::{Deserialize, Serialize};

use super::Embedding;

/// The smallest cosine similarity at which two faces count as one person (the value given for the SFace model).
pub const SAME_PERSON: f32 = 0.363;
/// Samples kept for one person.
pub const MAX_SAMPLES: usize = 8;

fn is_false(value: &bool) -> bool {
    !*value
}

/// One embedding a person is recognised by.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    #[serde(rename = "e")]
    pub embedding: Embedding,
    /// Id of the model that made the embedding.
    #[serde(rename = "m")]
    pub model: String,
    #[serde(rename = "h", default, skip_serializing_if = "is_false")]
    pub by_hand: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Person {
    pub id: u32,
    /// Empty for a person nobody has named.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Those assigned by hand first.
    #[serde(default)]
    pub samples: Vec<Sample>,
    /// Ids of the persons merged into this one: stored faces may still carry them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<u32>,
}

/// Who a stored face is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    /// May name a person that was deleted since.
    #[serde(rename = "i", default, skip_serializing_if = "Option::is_none")]
    pub person: Option<u32>,
    #[serde(rename = "h", default, skip_serializing_if = "is_false")]
    pub by_hand: bool,
    /// Persons the user said this face is not.
    #[serde(rename = "x", default, skip_serializing_if = "Vec::is_empty")]
    pub not: Vec<u32>,
}

/// Cuts to [`MAX_SAMPLES`] after a merge, which cannot tell which model is current: the model with the most samples
/// gives way, its last one first, so no model is left without a sample to be recognised by.
fn trim_samples(samples: &mut Vec<Sample>) {
    while samples.len() > MAX_SAMPLES {
        let count = |model: &str| samples.iter().filter(|held| held.model == model).count();
        let last_of_most = samples
            .iter()
            .enumerate()
            .max_by_key(|(_, sample)| count(&sample.model))
            .map(|(at, _)| at);
        let Some(at) = last_of_most else {
            return;
        };
        samples.remove(at);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct People {
    /// Ids are never given twice, so a face of a deleted person is nobody's.
    #[serde(rename = "next_id", default)]
    next_id: u32,
    #[serde(rename = "people", default)]
    list: Vec<Person>,
}

impl People {
    /// Forgets every person; the ids given so far stay taken.
    pub fn clear(&mut self) {
        let highest = self.highest_id();
        self.next_id = self.next_id.max(highest.saturating_add(1));
        self.list.clear();
    }

    fn highest_id(&self) -> u32 {
        self.list
            .iter()
            .flat_map(|person| person.also.iter().copied().chain([person.id]))
            .max()
            .unwrap_or(0)
    }

    pub fn all(&self) -> &[Person] {
        &self.list
    }

    /// The person that holds `id` now, itself or the one it was merged into.
    pub fn get(&self, id: u32) -> Option<&Person> {
        self.index_of(id).and_then(|index| self.list.get(index))
    }

    fn index_of(&self, id: u32) -> Option<usize> {
        self.list
            .iter()
            .position(|person| person.id == id || person.also.contains(&id))
    }

    fn resolve(&self, id: u32) -> Option<u32> {
        self.get(id).map(|person| person.id)
    }

    fn create(&mut self) -> u32 {
        let id = self.next_id.max(self.highest_id().saturating_add(1));
        self.next_id = id.saturating_add(1);
        self.list.push(Person {
            id,
            name: String::new(),
            samples: Vec::new(),
            also: Vec::new(),
        });
        id
    }

    /// The nearest person at [`SAME_PERSON`] or above; of equals, the one listed first.
    fn nearest(&self, embedding: &Embedding, model: &str, not: &[u32]) -> Option<u32> {
        let refused: Vec<u32> = not.iter().filter_map(|&id| self.resolve(id)).collect();
        let mut best: Option<(f32, u32)> = None;
        for person in self.list.iter().filter(|person| !refused.contains(&person.id)) {
            for sample in person.samples.iter().filter(|sample| sample.model == model) {
                let similarity = sample.embedding.cosine(embedding);
                if similarity >= SAME_PERSON && best.is_none_or(|(held, _)| similarity > held) {
                    best = Some((similarity, person.id));
                }
            }
        }
        best.map(|(_, id)| id)
    }

    fn add_sample(&mut self, id: u32, sample: Sample) {
        let Some(person) = self.index_of(id).and_then(|index| self.list.get_mut(index)) else {
            return;
        };
        // Samples of another model recognise nobody any more: they give way first.
        if person.samples.len() >= MAX_SAMPLES
            && let Some(other) = person.samples.iter().rposition(|held| held.model != sample.model)
        {
            person.samples.remove(other);
        }
        if sample.by_hand {
            let at = person.samples.iter().take_while(|held| held.by_hand).count();
            person.samples.insert(at, sample);
            // With nothing but hand samples, the oldest of them gives way.
            if person.samples.len() > MAX_SAMPLES {
                if at == MAX_SAMPLES {
                    person.samples.remove(0);
                } else {
                    person.samples.truncate(MAX_SAMPLES);
                }
            }
        } else if person.samples.len() < MAX_SAMPLES {
            person.samples.push(sample);
        }
    }

    /// Removes one sample made from this face.
    fn remove_sample(&mut self, id: u32, embedding: &Embedding, model: &str) {
        let Some(person) = self.index_of(id).and_then(|index| self.list.get_mut(index)) else {
            return;
        };
        let found = person
            .samples
            .iter()
            .position(|sample| sample.embedding == *embedding && sample.model == model);
        if let Some(at) = found {
            person.samples.remove(at);
        }
    }

    /// The face of person `id` was looked at again: its embedding was `before` and is `now`, each with its model.
    /// The sample made from it is renewed; after a change of model the person gets one of the new model.
    pub fn follow(&mut self, id: u32, before: (&Embedding, &str), now: (&Embedding, &str), by_hand: bool) {
        if before.1 != now.1 {
            let sample = Sample {
                embedding: *now.0,
                model: now.1.to_owned(),
                by_hand,
            };
            self.add_sample(id, sample);
            return;
        }
        let Some(person) = self.index_of(id).and_then(|index| self.list.get_mut(index)) else {
            return;
        };
        let held = person
            .samples
            .iter_mut()
            .find(|sample| sample.embedding == *before.0 && sample.model == before.1);
        if let Some(sample) = held {
            sample.embedding = *now.0;
        }
    }

    /// Gives a face without a person one. A face assigned by hand, or with a person that still exists, stays.
    pub fn place(&mut self, embedding: &Embedding, model: &str, tag: &mut Tag) {
        if tag.by_hand || tag.person.is_some_and(|id| self.get(id).is_some()) {
            return;
        }
        let id = match self.nearest(embedding, model, &tag.not) {
            Some(id) => id,
            None => self.create(),
        };
        tag.person = Some(id);
        let sample = Sample {
            embedding: *embedding,
            model: model.to_owned(),
            by_hand: false,
        };
        self.add_sample(id, sample);
    }

    /// The user says who the face is; `None`: somebody new. `false` when there is no such person.
    pub fn assign(&mut self, embedding: &Embedding, model: &str, tag: &mut Tag, person: Option<u32>) -> bool {
        let id = match person {
            Some(id) => match self.resolve(id) {
                Some(id) => id,
                None => return false,
            },
            None => self.create(),
        };
        if let Some(old) = tag.person {
            self.remove_sample(old, embedding, model);
        }
        tag.not.retain(|&refused| self.resolve(refused) != Some(id));
        tag.person = Some(id);
        tag.by_hand = true;
        let sample = Sample {
            embedding: *embedding,
            model: model.to_owned(),
            by_hand: true,
        };
        self.add_sample(id, sample);
        true
    }

    /// The user says the face is not the person it has. `false` when it has none.
    pub fn reject(&mut self, embedding: &Embedding, model: &str, tag: &mut Tag) -> bool {
        let Some(old) = tag.person.take() else {
            return false;
        };
        self.remove_sample(old, embedding, model);
        if !tag.not.contains(&old) {
            tag.not.push(old);
        }
        tag.by_hand = false;
        true
    }

    pub fn rename(&mut self, id: u32, name: &str) -> bool {
        let Some(person) = self.index_of(id).and_then(|index| self.list.get_mut(index)) else {
            return false;
        };
        name.trim().clone_into(&mut person.name);
        true
    }

    /// `from` becomes part of `into`, which keeps its name if it has one.
    pub fn merge(&mut self, into: u32, from: u32) -> bool {
        let (Some(into), Some(from)) = (self.resolve(into), self.resolve(from)) else {
            return false;
        };
        if into == from {
            return false;
        }
        let Some(at) = self.index_of(from) else {
            return false;
        };
        let gone = self.list.remove(at);
        let Some(person) = self.index_of(into).and_then(|index| self.list.get_mut(index)) else {
            return false;
        };
        if person.name.is_empty() {
            person.name = gone.name;
        }
        person.also.push(gone.id);
        person.also.extend(gone.also);
        person.samples.extend(gone.samples);
        // Stable: each group keeps its order.
        person.samples.sort_by_key(|sample| !sample.by_hand);
        trim_samples(&mut person.samples);
        true
    }

    /// Forgets the person, name and samples; stored faces that carry the id stay as they are.
    pub fn delete(&mut self, id: u32) -> bool {
        match self.index_of(id) {
            Some(at) => {
                self.list.remove(at);
                true
            }
            None => false,
        }
    }
}
