use std::collections::HashMap;

use lopdf::{dictionary, Document, Object, ObjectId};

#[derive(Debug, Clone)]
pub struct RemappedOutlineItem {
    pub title: String,
    pub target_page_id: ObjectId,
}

/// Collects top-level `/Outlines` items from `source_doc` whose `/Dest` points to
/// a page ID present in `page_id_map`, remapping each destination to its new page ID.
pub fn collect_surviving_outlines(
    source_doc: &Document,
    page_id_map: &HashMap<ObjectId, ObjectId>,
) -> Vec<RemappedOutlineItem> {
    let Ok(catalog) = source_doc.catalog() else {
        return Vec::new();
    };
    let Ok(Object::Reference(outlines_id)) = catalog.get(b"Outlines").cloned() else {
        return Vec::new();
    };
    let Ok(outlines_dict) = source_doc.get_dictionary(outlines_id) else {
        return Vec::new();
    };
    let Ok(Object::Reference(first_id)) = outlines_dict.get(b"First").cloned() else {
        return Vec::new();
    };

    let mut items = Vec::new();
    let mut current = Some(first_id);
    let mut visited = 0usize;

    while let Some(item_id) = current {
        if visited > 10_000 {
            break;
        }
        visited += 1;

        let Ok(item_dict) = source_doc.get_dictionary(item_id) else {
            break;
        };

        if let Some(target_old_page) = extract_dest_page_id(source_doc, item_dict) {
            if let Some(&new_page_id) = page_id_map.get(&target_old_page) {
                let title = match item_dict.get(b"Title") {
                    Ok(Object::String(bytes, _)) => String::from_utf8_lossy(bytes).into_owned(),
                    _ => "Untitled".to_string(),
                };
                items.push(RemappedOutlineItem {
                    title,
                    target_page_id: new_page_id,
                });
            }
        }

        current = match item_dict.get(b"Next") {
            Ok(Object::Reference(next_id)) => Some(*next_id),
            _ => None,
        };
    }

    items
}

/// Writes `items` into `target_doc` as a clean `/Outlines` tree and returns its `ObjectId`.
pub fn attach_outlines(
    target_doc: &mut Document,
    items: &[RemappedOutlineItem],
) -> Option<ObjectId> {
    if items.is_empty() {
        return None;
    }

    let outlines_id = target_doc.new_object_id();
    let item_ids: Vec<ObjectId> = (0..items.len())
        .map(|_| target_doc.new_object_id())
        .collect();

    for (idx, item) in items.iter().enumerate() {
        let mut dict = dictionary! {
            "Title" => Object::string_literal(item.title.as_str()),
            "Parent" => outlines_id,
            "Dest" => vec![item.target_page_id.into(), "Fit".into()],
        };
        if idx > 0 {
            dict.set("Prev", item_ids[idx - 1]);
        }
        if idx + 1 < items.len() {
            dict.set("Next", item_ids[idx + 1]);
        }
        target_doc
            .objects
            .insert(item_ids[idx], Object::Dictionary(dict));
    }

    target_doc.objects.insert(
        outlines_id,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => item_ids[0],
            "Last" => item_ids[item_ids.len() - 1],
            "Count" => items.len() as i64,
        }),
    );

    Some(outlines_id)
}

fn extract_dest_page_id(doc: &Document, item_dict: &lopdf::Dictionary) -> Option<ObjectId> {
    if let Ok(dest) = item_dict.get(b"Dest") {
        if let Some(page_id) = dest_array_page_id(dest) {
            return Some(page_id);
        }
    }
    if let Ok(Object::Reference(action_id)) = item_dict.get(b"A") {
        if let Ok(action_dict) = doc.get_dictionary(*action_id) {
            if let Ok(dest) = action_dict.get(b"D") {
                return dest_array_page_id(dest);
            }
        }
    }
    None
}

fn dest_array_page_id(obj: &Object) -> Option<ObjectId> {
    if let Object::Array(arr) = obj {
        if let Some(Object::Reference(id)) = arr.first() {
            return Some(*id);
        }
    }
    None
}
