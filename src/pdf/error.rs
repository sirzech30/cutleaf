use thiserror::Error;

#[derive(Debug, Error)]
pub enum PdfError {
    #[error("failed to read PDF '{path}': {source}")]
    ReadFailed {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to write PDF '{path}': {source}")]
    WriteFailed {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("NEEDS_PASSWORD: this PDF is encrypted and requires a password")]
    NeedsPassword,

    #[error("INVALID_PASSWORD: the supplied password is incorrect")]
    InvalidPassword,

    #[error("invalid PDF structure: {0}")]
    InvalidDocument(String),

    #[error("refusing to overwrite open source PDF '{0}'")]
    SamePathConflict(String),
}
