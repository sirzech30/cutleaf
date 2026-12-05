use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct RedactionRect {
    pub id: u64,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone)]
pub struct SignaturePlacement {
    pub id: u64,
    pub image_png_base64: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone)]
pub struct PageRef {
    pub id: u64,
    pub source_path: String,
    pub source_name: String,
    pub source_page_index: u32,
    pub width_pt: f32,
    pub height_pt: f32,
    pub base_rotation: i32,
    pub rotation_delta: i32,
    pub redactions: Vec<RedactionRect>,
    pub signatures: Vec<SignaturePlacement>,
}

#[derive(Debug, Default)]
pub struct Workspace {
    pub pages: Vec<PageRef>,
    pub selected_ids: HashSet<u64>,
    pub passwords: HashMap<String, String>,
    pub past: Vec<Vec<PageRef>>,
    pub future: Vec<Vec<PageRef>>,
    next_id: u64,
}

impl Workspace {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn push_history(&mut self) {
        if self.past.len() >= 30 {
            self.past.remove(0);
        }
        self.past.push(self.pages.clone());
        self.future.clear();
    }

    pub fn add_pages(&mut self, pages: Vec<PageRef>, password: Option<(String, String)>) {
        self.push_history();
        if let Some((path, pw)) = password {
            self.passwords.insert(path, pw);
        }
        self.pages.extend(pages);
    }

    pub fn reorder_page(&mut self, from_index: usize, to_index: usize) {
        if from_index == to_index || from_index >= self.pages.len() || to_index >= self.pages.len()
        {
            return;
        }
        self.push_history();
        let page = self.pages.remove(from_index);
        self.pages.insert(to_index, page);
    }

    pub fn rotate_page(&mut self, page_id: u64, delta: i32) {
        if !self.pages.iter().any(|p| p.id == page_id) {
            return;
        }
        self.push_history();
        for p in &mut self.pages {
            if p.id == page_id {
                p.rotation_delta = (p.rotation_delta + delta).rem_euclid(360);
            }
        }
    }

    pub fn rotate_selected(&mut self, delta: i32) {
        if self.selected_ids.is_empty() {
            return;
        }
        self.push_history();
        for p in &mut self.pages {
            if self.selected_ids.contains(&p.id) {
                p.rotation_delta = (p.rotation_delta + delta).rem_euclid(360);
            }
        }
    }

    pub fn toggle_select(&mut self, page_id: u64) {
        if !self.selected_ids.remove(&page_id) {
            self.selected_ids.insert(page_id);
        }
    }

    pub fn select_all(&mut self) {
        self.selected_ids = self.pages.iter().map(|p| p.id).collect();
    }

    pub fn clear_selection(&mut self) {
        self.selected_ids.clear();
    }

    pub fn clear_all(&mut self) {
        if self.pages.is_empty() {
            return;
        }
        self.push_history();
        self.pages.clear();
        self.selected_ids.clear();
    }

    pub fn delete_selected(&mut self) {
        if self.selected_ids.is_empty() {
            return;
        }
        self.push_history();
        self.pages.retain(|p| !self.selected_ids.contains(&p.id));
        self.selected_ids.clear();
    }

    pub fn add_redaction(&mut self, page_id: u64, x: f32, y: f32, width: f32, height: f32) {
        if width <= 0.01 || height <= 0.01 || !self.pages.iter().any(|p| p.id == page_id) {
            return;
        }
        let id = self.alloc_id();
        self.push_history();
        if let Some(p) = self.pages.iter_mut().find(|p| p.id == page_id) {
            p.redactions.push(RedactionRect {
                id,
                x,
                y,
                width,
                height,
            });
        }
    }

    pub fn undo_redaction(&mut self, page_id: u64) {
        let has_any = self
            .pages
            .iter()
            .find(|p| p.id == page_id)
            .is_some_and(|p| !p.redactions.is_empty());
        if !has_any {
            return;
        }
        self.push_history();
        if let Some(p) = self.pages.iter_mut().find(|p| p.id == page_id) {
            p.redactions.pop();
        }
    }

    pub fn clear_redactions(&mut self, page_id: u64) {
        let has_any = self
            .pages
            .iter()
            .find(|p| p.id == page_id)
            .is_some_and(|p| !p.redactions.is_empty());
        if !has_any {
            return;
        }
        self.push_history();
        if let Some(p) = self.pages.iter_mut().find(|p| p.id == page_id) {
            p.redactions.clear();
        }
    }

    pub fn add_signature(&mut self, page_id: u64, image_png_base64: String) -> Option<u64> {
        if !self.pages.iter().any(|p| p.id == page_id) {
            return None;
        }
        let id = self.alloc_id();
        self.push_history();
        if let Some(p) = self.pages.iter_mut().find(|p| p.id == page_id) {
            p.signatures.push(SignaturePlacement {
                id,
                image_png_base64,
                x: 0.6,
                y: 0.8,
                width: 0.3,
                height: 0.1,
            });
        }
        Some(id)
    }

    pub fn commit_signature_transform(
        &mut self,
        page_id: u64,
        sig_id: u64,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) {
        let exists = self
            .pages
            .iter()
            .find(|p| p.id == page_id)
            .is_some_and(|p| p.signatures.iter().any(|s| s.id == sig_id));
        if !exists {
            return;
        }
        self.push_history();
        if let Some(p) = self.pages.iter_mut().find(|p| p.id == page_id) {
            if let Some(s) = p.signatures.iter_mut().find(|s| s.id == sig_id) {
                s.x = x;
                s.y = y;
                s.width = width;
                s.height = height;
            }
        }
    }

    pub fn remove_signature(&mut self, page_id: u64, sig_id: u64) {
        let exists = self
            .pages
            .iter()
            .find(|p| p.id == page_id)
            .is_some_and(|p| p.signatures.iter().any(|s| s.id == sig_id));
        if !exists {
            return;
        }
        self.push_history();
        if let Some(p) = self.pages.iter_mut().find(|p| p.id == page_id) {
            p.signatures.retain(|s| s.id != sig_id);
        }
    }

    pub fn remove_signature_by_id(&mut self, sig_id: u64) {
        let Some(page_id) = self
            .pages
            .iter()
            .find(|p| p.signatures.iter().any(|s| s.id == sig_id))
            .map(|p| p.id)
        else {
            return;
        };
        self.remove_signature(page_id, sig_id);
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.past.pop() else {
            return false;
        };
        self.future.push(self.pages.clone());
        self.pages = prev;
        self.selected_ids.clear();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.future.pop() else {
            return false;
        };
        self.past.push(self.pages.clone());
        self.pages = next;
        self.selected_ids.clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_page(ws: &mut Workspace, idx: u32) -> PageRef {
        PageRef {
            id: ws.alloc_id(),
            source_path: "/tmp/a.pdf".to_string(),
            source_name: "a.pdf".to_string(),
            source_page_index: idx,
            width_pt: 612.0,
            height_pt: 792.0,
            base_rotation: 0,
            rotation_delta: 0,
            redactions: Vec::new(),
            signatures: Vec::new(),
        }
    }

    #[test]
    fn undo_redo_and_signature_transform() {
        let mut ws = Workspace::new();
        let p0 = sample_page(&mut ws, 0);
        let p1 = sample_page(&mut ws, 1);
        let p0_id = p0.id;
        ws.add_pages(vec![p0, p1], None);

        let sig_id = ws.add_signature(p0_id, "AAAA".to_string()).unwrap();
        ws.commit_signature_transform(p0_id, sig_id, 0.25, 0.35, 0.4, 0.13);
        assert!((ws.pages[0].signatures[0].x - 0.25).abs() < 1e-5);

        assert!(ws.undo());
        assert!((ws.pages[0].signatures[0].x - 0.6).abs() < 1e-5);

        assert!(ws.redo());
        assert!((ws.pages[0].signatures[0].x - 0.25).abs() < 1e-5);

        ws.remove_signature_by_id(sig_id);
        assert!(ws.pages[0].signatures.is_empty());

        ws.select_all();
        assert_eq!(ws.selected_ids.len(), 2);
        ws.clear_selection();
        assert!(ws.selected_ids.is_empty());

        ws.clear_all();
        assert!(ws.pages.is_empty());
        assert!(ws.undo());
        assert_eq!(ws.pages.len(), 2);
    }

    #[test]
    fn workspace_reorder_rotate_delete_and_redactions() {
        let mut ws = Workspace::new();
        let p0 = sample_page(&mut ws, 0);
        let p1 = sample_page(&mut ws, 1);
        let p0_id = p0.id;
        let p1_id = p1.id;
        ws.add_pages(vec![p0, p1], None);

        ws.reorder_page(0, 1);
        assert_eq!(ws.pages[0].id, p1_id);
        assert_eq!(ws.pages[1].id, p0_id);

        ws.rotate_page(p0_id, 90);
        assert_eq!(ws.pages[1].rotation_delta, 90);

        ws.toggle_select(p1_id);
        assert!(ws.selected_ids.contains(&p1_id));
        ws.rotate_selected(180);
        assert_eq!(ws.pages[0].rotation_delta, 180);

        ws.add_redaction(p0_id, 0.1, 0.2, 0.3, 0.1);
        ws.add_redaction(p0_id, 0.4, 0.5, 0.2, 0.1);
        assert_eq!(ws.pages[1].redactions.len(), 2);
        ws.undo_redaction(p0_id);
        assert_eq!(ws.pages[1].redactions.len(), 1);
        ws.clear_redactions(p0_id);
        assert!(ws.pages[1].redactions.is_empty());

        ws.delete_selected();
        assert_eq!(ws.pages.len(), 1);
        assert_eq!(ws.pages[0].id, p0_id);
    }
}
