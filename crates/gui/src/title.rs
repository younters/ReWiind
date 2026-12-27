//! One library entry as the home menu shows it.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Title {
    pub key: String,
    pub name: String,
    pub full_name: String,
    pub maker: String,
    pub description: String,
    pub code: String,
    pub platform: String,
    /// 96 × 32 RGBA, when the banner picture decoded.
    pub banner: Option<Vec<u8>>,
    pub unavailable: Option<String>,
    /// Seconds since the Unix epoch.
    pub last_played: Option<u64>,
    pub saves: Option<u64>,
    pub shared_card: bool,
}
