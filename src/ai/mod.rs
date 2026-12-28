//! Programele de AI de pe calculator pot citi mesajele din conturile alese: `rimimail --mcp`.

pub mod connect;
pub mod mcp;
pub mod words;

use crate::model::Account;

/// Dacă utilizatorul a ales contul pentru programele de AI. După adresă, nu după id: id-urile pornesc de
/// la capăt când baza se șterge, iar alegerea rămâne în setări.
pub fn allows(list: &[String], account: &Account) -> bool {
    list.iter().any(|address| address.eq_ignore_ascii_case(&account.settings.email))
}
