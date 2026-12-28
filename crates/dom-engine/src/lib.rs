//! Ferrous DOM & Rendering Engine
//!
//! Scaffold for HTML parsing, DOM tree, CSS layout/styling, and native
//! windowing/compositing wired to `ferrous-web-runtime`.

/// Placeholder document representation for upcoming DOM/layout integration.
#[derive(Debug, Default)]
pub struct Document {
    pub title: String,
}

impl Document {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_document() {
        let doc = Document::new("Ferrous");
        assert_eq!(doc.title, "Ferrous");
    }
}
