//! A fake Outline API holding one workspace's documents in memory, for
//! route tests that publish, pull, move, and archive.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

/// The bearer token the fake accepts.
pub const OUTLINE_TOKEN: &str = "outline-test-token";

/// One document as Outline stores it.
#[derive(Debug, Clone)]
pub struct OutlineDocument {
    pub title: String,
    pub text: String,
    pub collection_id: String,
    pub parent_document_id: Option<String>,
    pub archived: bool,
    pub revision: u64,
}

/// The workspace: documents by ID, and every API method called, in order.
#[derive(Debug, Default)]
pub struct OutlineWorkspace {
    pub documents: BTreeMap<String, OutlineDocument>,
    pub calls: Vec<String>,
}

impl OutlineWorkspace {
    /// The live documents of `collection_id` by title.
    #[must_use]
    pub fn texts(&self, collection_id: &str) -> BTreeMap<String, String> {
        self.documents
            .values()
            .filter(|document| document.collection_id == collection_id && !document.archived)
            .map(|document| (document.title.clone(), document.text.clone()))
            .collect()
    }

    /// How often method `name` (such as `documents.create`) was called.
    #[must_use]
    pub fn count(&self, name: &str) -> usize {
        self.calls.iter().filter(|call| *call == name).count()
    }

    /// Edits a document as another Outline user would.
    pub fn edit(&mut self, title: &str, text: &str) {
        let document = self
            .documents
            .values_mut()
            .find(|document| document.title == title && !document.archived)
            .unwrap_or_else(|| panic!("no Outline document titled {title}"));
        document.text = text.to_string();
        document.revision += 1;
    }
}

pub type SharedOutline = Arc<Mutex<OutlineWorkspace>>;

fn document_json(id: &str, document: &OutlineDocument) -> Value {
    json!({
        "id": id,
        "title": document.title,
        "text": document.text,
        "collectionId": document.collection_id,
        "parentDocumentId": document.parent_document_id,
        "archivedAt": document.archived.then_some("2026-12-25T00:00:00.000Z"),
        "revision": document.revision,
        "updatedAt": format!("2026-12-25T00:00:{:02}.000Z", document.revision % 60),
    })
}

/// Serves `workspace` at `http://127.0.0.1:<port>` until the test ends.
pub fn spawn_outline(workspace: SharedOutline) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("fake Outline listener");
    let address = listener.local_addr().expect("fake Outline address");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (head, body) = read_request(&mut stream);
            let method = head
                .split_whitespace()
                .nth(1)
                .and_then(|target| target.strip_prefix("/api/"))
                .unwrap_or_default()
                .to_string();
            let authorized = head
                .to_ascii_lowercase()
                .contains(&format!("authorization: bearer {OUTLINE_TOKEN}"));
            let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let (status, reply) = if authorized {
                let mut workspace = workspace.lock().expect("fake Outline workspace");
                workspace.calls.push(method.clone());
                answer(&mut workspace, &method, &request)
            } else {
                (
                    "401 Unauthorized",
                    json!({"ok": false, "error": "authentication_required"}),
                )
            };
            let reply = reply.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    format!("http://{address}")
}

fn answer(
    workspace: &mut OutlineWorkspace,
    method: &str,
    request: &Value,
) -> (&'static str, Value) {
    let text = |key: &str| request[key].as_str().map(str::to_string);
    let not_found = (
        "404 Not Found",
        json!({"ok": false, "error": "not_found", "message": "Document not found"}),
    );
    match method {
        "documents.list" => {
            let collection = text("collectionId").unwrap_or_default();
            let offset = usize::try_from(request["offset"].as_u64().unwrap_or(0)).unwrap();
            let limit = usize::try_from(request["limit"].as_u64().unwrap_or(25)).unwrap();
            let all = workspace
                .documents
                .iter()
                .filter(|(_, document)| document.collection_id == collection && !document.archived)
                .map(|(id, document)| document_json(id, document))
                .collect::<Vec<_>>();
            let total = all.len();
            let page = all.into_iter().skip(offset).take(limit).collect::<Vec<_>>();
            (
                "200 OK",
                json!({"ok": true, "data": page, "pagination": {"offset": offset, "limit": limit, "total": total}}),
            )
        }
        "documents.info" => match text("id").and_then(|id| {
            workspace
                .documents
                .get(&id)
                .map(|document| document_json(&id, document))
        }) {
            Some(document) => ("200 OK", json!({"ok": true, "data": document})),
            None => not_found,
        },
        "documents.create" => {
            let id = text("id").unwrap_or_else(|| format!("doc-{}", workspace.documents.len()));
            let document = OutlineDocument {
                title: text("title").unwrap_or_default(),
                text: text("text").unwrap_or_default(),
                collection_id: text("collectionId").unwrap_or_default(),
                parent_document_id: text("parentDocumentId"),
                archived: false,
                revision: 1,
            };
            let reply = document_json(&id, &document);
            workspace.documents.insert(id, document);
            ("200 OK", json!({"ok": true, "data": reply}))
        }
        "documents.update" | "documents.move" | "documents.archive" | "documents.restore" => {
            let Some(id) = text("id") else {
                return not_found;
            };
            let Some(document) = workspace.documents.get_mut(&id) else {
                return not_found;
            };
            match method {
                "documents.update" => {
                    if let Some(title) = text("title") {
                        document.title = title;
                    }
                    if let Some(body) = text("text") {
                        document.text = body;
                    }
                }
                "documents.move" => {
                    if let Some(collection) = text("collectionId") {
                        document.collection_id = collection;
                    }
                    document.parent_document_id = text("parentDocumentId");
                }
                "documents.archive" => document.archived = true,
                _ => document.archived = false,
            }
            document.revision += 1;
            let reply = document_json(&id, document);
            ("200 OK", json!({"ok": true, "data": reply}))
        }
        "collections.info" => (
            "200 OK",
            json!({"ok": true, "data": {"id": text("id").unwrap_or_default(), "name": "Wiki"}}),
        ),
        _ => (
            "404 Not Found",
            json!({"ok": false, "error": "not_found", "message": format!("no fake for {method}")}),
        ),
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
    let mut raw = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = stream.read(&mut buffer).unwrap_or(0);
        raw.extend_from_slice(&buffer[..read]);
        if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..end]).to_string();
            let length = head
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if raw.len() >= end + 4 + length || read == 0 {
                return (head, raw[end + 4..].to_vec());
            }
        } else if read == 0 {
            return (String::from_utf8_lossy(&raw).to_string(), Vec::new());
        }
    }
}
