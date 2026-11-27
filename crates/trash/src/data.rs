use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct Data {
    pub revision: String,
    pub movie: Guide,
    pub series: Guide,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Guide {
    pub formats: Vec<Format>,
    pub groups: Vec<Group>,
    pub profiles: Vec<Profile>,
    pub sizes: Vec<Sizes>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Format {
    pub id: String,
    pub name: String,
    pub scores: Vec<(String, i32)>,
    pub conditions: Vec<Condition>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Condition {
    pub name: String,
    pub test: Test,
    pub negate: bool,
    pub required: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Test {
    ReleaseTitle(String),
    ReleaseGroup(String),
    Source(i32),
    Resolution(i32),
    QualityModifier(i32),
    Language { id: i32, except: bool },
    ReleaseType(i32),
    IndexerFlag(i32),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub default: bool,
    pub formats: Vec<GroupFormat>,
    pub profiles: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GroupFormat {
    pub id: String,
    pub required: bool,
    pub default: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub score_set: Option<String>,
    pub min_format_score: i32,
    pub language: Option<String>,
    pub size_table: Option<String>,
    pub items: Vec<Item>,
    pub formats: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub allowed: bool,
    pub qualities: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Sizes {
    pub id: String,
    pub kind: String,
    pub qualities: Vec<Size>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Size {
    pub quality: String,
    pub min: f64,
    pub preferred: f64,
    pub max: f64,
}
