pub mod apps;
pub mod calc;
pub mod niri;

use std::sync::Arc;

use crate::Provider;

/// All built-in providers that are usable in the current environment.
pub fn defaults() -> Vec<Arc<dyn Provider>> {
    let mut v: Vec<Arc<dyn Provider>> = vec![Arc::new(calc::Calc), Arc::new(apps::Apps::new())];
    if let Some(n) = niri::Windows::new() {
        v.push(Arc::new(n));
    }
    v
}
