//! Invitațiile din calendar primite prin mail.

/// Ce răspunde utilizatorul la o invitație.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    Maybe,
    No,
}

impl Answer {
    /// Numărul din baza de date.
    pub fn id(self) -> i64 {
        self as i64
    }

    pub fn from_id(id: i64) -> Option<Self> {
        [Self::Yes, Self::Maybe, Self::No].into_iter().find(|a| a.id() == id)
    }
}
