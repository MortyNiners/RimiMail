//! Programele de AI care citesc mesajele de aici: `rimimail --mcp`.

use crate::model::Account;

/// Dacă utilizatorul a ales contul pentru programele de AI. După adresă, nu după id: id-urile pornesc de
/// la capăt când baza se șterge, iar alegerea rămâne în setări.
#[cfg_attr(not(test), expect(dead_code))]
pub fn allows(list: &[String], account: &Account) -> bool {
    list.iter().any(|address| address.eq_ignore_ascii_case(&account.settings.email))
}
