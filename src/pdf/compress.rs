use lopdf::Document;

/// Compresses uncompressed streams, prunes unreachable objects, and renumbers IDs.
pub fn compress_document(doc: &mut Document) {
    doc.compress();
    doc.prune_objects();
    doc.renumber_objects();
}
