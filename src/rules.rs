//! Regulile simple pentru mesajele noi din Inbox: o condiție și o acțiune.

/// Unde se caută `Rule::value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    From,
    Subject,
}

impl Field {
    /// Numele din baza de date.
    pub fn id(self) -> &'static str {
        match self {
            Self::From => "from",
            Self::Subject => "subject",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        [Self::From, Self::Subject].into_iter().find(|f| f.id() == id)
    }
}

/// Ce face o regulă. Ștergerea și Spamul lipsesc intenționat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Mută în dosarul cu acest nume de pe server, al contului regulii.
    Folder(String),
    Archive,
    Seen,
    Star,
}

impl Action {
    /// Numele din baza de date.
    pub fn id(&self) -> &'static str {
        match self {
            Self::Folder(_) => "folder",
            Self::Archive => "archive",
            Self::Seen => "seen",
            Self::Star => "star",
        }
    }

    /// `folder` contează doar pentru mutarea într-un dosar.
    pub fn from_id(id: &str, folder: String) -> Option<Self> {
        [Self::Folder(folder), Self::Archive, Self::Seen, Self::Star].into_iter().find(|a| a.id() == id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// 0 până la prima salvare. Dintre două mutări, câștigă regula mai veche, cu id-ul mai mic.
    pub id: i64,
    pub field: Field,
    pub value: String,
    pub action: Action,
    /// None înseamnă toate conturile.
    pub account: Option<i64>,
    /// Secunde Unix; mesajele primite înainte nu se ating.
    pub created: i64,
}
