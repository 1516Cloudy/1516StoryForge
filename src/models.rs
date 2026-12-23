use serde::{Deserialize, Serialize};
use serde_json::Value;

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub title: String,
    pub author: String,
    pub description: String,
    pub style: String,
    pub aspect_ratio: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chapter {
    pub id: String,
    pub project_id: String,
    pub number: u32,
    pub title: String,
    pub content: String,
    pub summary: String,
    pub status: String,
    pub script: Option<Storyboard>,
    pub video_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Storyboard {
    pub title: String,
    pub summary: String,
    pub shots: Vec<Shot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Shot {
    #[serde(default = "new_id")]
    pub id: String,
    pub number: u32,
    pub description: String,
    #[serde(default)]
    pub dialogue: String,
    #[serde(default)]
    pub narration: String,
    pub camera: String,
    pub duration_seconds: u32,
    #[serde(default)]
    pub character_ids: Vec<String>,
    pub image_prompt: String,
    pub video_prompt: String,
    #[serde(default)]
    pub image_url: Option<String>,
    #[serde(default)]
    pub video_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Character {
    pub id: String,
    pub project_id: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub description: String,
    pub appearance: String,
    #[serde(default)]
    pub voice: String,
    #[serde(default)]
    pub wardrobe: String,
    pub reference_image_url: Option<String>,
    pub seed: u64,
    pub locked: bool,
    pub version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    pub model: String,
    pub enabled: bool,
    #[serde(default)]
    pub config: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub project_id: String,
    pub chapter_id: Option<String>,
    pub kind: String,
    pub status: String,
    pub progress: u8,
    pub message: String,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub provider_id: Option<String>,
    #[serde(default)]
    pub payload: Value,
}
