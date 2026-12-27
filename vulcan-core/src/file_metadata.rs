use crate::expression::functions::date_components;
use crate::properties::{ListItemPosition, NoteListItemRecord, NoteRecord, NoteTaskRecord};
use crate::tasks::inject_task_recurrence_fields;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, Default)]
pub struct FileMetadataResolver;

impl FileMetadataResolver {
    #[must_use]
    pub fn field(note: &NoteRecord, field: &str) -> Value {
        match field {
            "path" => Value::String(note.document_path.clone()),
            "name" | "basename" => Value::String(note.file_name.clone()),
            "ext" => Value::String(note.file_ext.clone()),
            "folder" => Value::String(folder_for_path(&note.document_path)),
            "link" => Value::String(synthetic_file_link(&note.document_path, &note.file_ext)),
            "size" => Value::Number(note.file_size.into()),
            "mtime" => Value::Number(note.file_mtime.into()),
            "ctime" => Value::Number(note.file_ctime.into()),
            "mday" => Value::String(day_string_for_timestamp(note.file_mtime)),
            "cday" => Value::String(day_string_for_timestamp(note.file_ctime)),
            "tags" => json_string_array(expand_explicit_tags(&note.tags)),
            "etags" => json_string_array(note.tags.clone()),
            "outlinks" | "links" => json_string_array(note.links.clone()),
            "inlinks" => json_string_array(note.inlinks.clone()),
            "aliases" => json_string_array(note.aliases.clone()),
            "bindings" => Value::Array(note.bindings.clone()),
            "relationships" => Value::Array(note.relationships.clone()),
            "tasks" => Value::Array(Self::tasks(note).as_ref().clone()),
            "lists" => Value::Array(list_item_objects(note)),
            "frontmatter" => note.frontmatter.clone(),
            "properties" => note.properties.clone(),
            "day" => resolve_file_day(note).map_or(Value::Null, Value::String),
            "starred" => Value::Bool(note.starred),
            _ => Value::Null,
        }
    }

    /// The note's task objects (`file.tasks`), built once per record.
    #[must_use]
    pub fn tasks(note: &NoteRecord) -> std::sync::Arc<Vec<Value>> {
        crate::properties::NoteDerived::tasks(note, || task_objects(note))
    }

    #[must_use]
    pub fn object(note: &NoteRecord) -> Value {
        Self::object_with_placeholders(note, &[])
    }

    /// [`Self::object`] with `null` in place of each field in
    /// `placeholders`, which is never computed. It holds the fields
    /// Dataview's page objects carry: `file.bindings`, Vulcan's own, is
    /// read by name only, so script pages keep Dataview's shape.
    #[must_use]
    pub fn object_with_placeholders(note: &NoteRecord, placeholders: &[&str]) -> Value {
        let mut object = Map::new();
        for field in [
            "path",
            "name",
            "basename",
            "ext",
            "folder",
            "link",
            "size",
            "ctime",
            "cday",
            "mtime",
            "mday",
            "tags",
            "etags",
            "inlinks",
            "outlinks",
            "aliases",
            "tasks",
            "lists",
            "frontmatter",
            "day",
            "starred",
            "properties",
        ] {
            let value = if placeholders.contains(&field) {
                Value::Null
            } else {
                Self::field(note, field)
            };
            object.insert(field.to_string(), value);
        }
        Value::Object(object)
    }
}

#[must_use]
pub(crate) fn synthetic_file_link(path: &str, ext: &str) -> String {
    if ext == "md" {
        format!("[[{}]]", path.strip_suffix(".md").unwrap_or(path))
    } else {
        format!("[[{path}]]")
    }
}

fn json_string_array(values: Vec<String>) -> Value {
    Value::Array(values.into_iter().map(Value::String).collect())
}

fn list_item_objects(note: &NoteRecord) -> Vec<Value> {
    let by_id = note
        .list_items
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect::<HashMap<_, _>>();
    let mut children_by_parent: HashMap<&str, Vec<&NoteListItemRecord>> = HashMap::new();
    for item in &note.list_items {
        if let Some(parent_id) = item.parent_item_id.as_deref() {
            children_by_parent.entry(parent_id).or_default().push(item);
        }
    }
    for children in children_by_parent.values_mut() {
        children.sort_by_key(|item| (item.line_number, item.byte_offset));
    }

    note.list_items
        .iter()
        .map(|item| list_item_object(item, note, &by_id, &children_by_parent))
        .collect()
}

fn list_item_object(
    item: &NoteListItemRecord,
    note: &NoteRecord,
    by_id: &HashMap<&str, &NoteListItemRecord>,
    children_by_parent: &HashMap<&str, Vec<&NoteListItemRecord>>,
) -> Value {
    let parent = item
        .parent_item_id
        .as_deref()
        .and_then(|parent_id| by_id.get(parent_id))
        .map_or(Value::Null, |parent| {
            Value::Number(parent.line_number.into())
        });
    let children = children_by_parent
        .get(item.id.as_str())
        .map_or_default(|children| {
            children
                .iter()
                .map(|child| list_item_object(child, note, by_id, children_by_parent))
                .collect()
        });

    let mut object = Map::new();
    object.insert("text".to_string(), Value::String(item.text.clone()));
    object.insert("line".to_string(), Value::Number(item.line_number.into()));
    object.insert(
        "lineCount".to_string(),
        Value::Number(item.line_count.into()),
    );
    object.insert(
        "path".to_string(),
        Value::String(note.document_path.clone()),
    );
    object.insert(
        "section".to_string(),
        section_link(&note.document_path, item.section_heading.as_deref())
            .map_or(Value::Null, Value::String),
    );
    object.insert(
        "link".to_string(),
        Value::String(list_item_link(note, item)),
    );
    object.insert("tags".to_string(), json_string_array(item.tags.clone()));
    object.insert(
        "outlinks".to_string(),
        json_string_array(item.outlinks.clone()),
    );
    object.insert("children".to_string(), Value::Array(children));
    object.insert("parent".to_string(), parent);
    object.insert("task".to_string(), Value::Bool(item.is_task));
    object.insert("annotated".to_string(), Value::Bool(item.annotated));
    object.insert(
        "blockId".to_string(),
        item.block_id.clone().map_or(Value::Null, Value::String),
    );
    for (key, value) in &item.properties {
        object.insert(key.clone(), value.clone());
    }
    Value::Object(object)
}

fn task_objects(note: &NoteRecord) -> Vec<Value> {
    let list_by_id = note
        .list_items
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect::<HashMap<_, _>>();
    let task_by_id = note
        .tasks
        .iter()
        .map(|task| (task.id.as_str(), task))
        .collect::<HashMap<_, _>>();
    let mut task_children: HashMap<&str, Vec<&NoteTaskRecord>> = HashMap::new();
    for task in &note.tasks {
        if let Some(parent_task_id) = task.parent_task_id.as_deref() {
            task_children.entry(parent_task_id).or_default().push(task);
        }
    }
    for children in task_children.values_mut() {
        children.sort_by_key(|task| (task.line_number, task.byte_offset));
    }

    note.tasks
        .iter()
        .map(|task| task_object(task, note, &list_by_id, &task_by_id, &task_children))
        .collect()
}

fn task_object(
    task: &NoteTaskRecord,
    note: &NoteRecord,
    list_by_id: &HashMap<&str, &NoteListItemRecord>,
    task_by_id: &HashMap<&str, &NoteTaskRecord>,
    task_children: &HashMap<&str, Vec<&NoteTaskRecord>>,
) -> Value {
    let mut object = list_by_id
        .get(task.list_item_id.as_str())
        .map_or_else(Map::new, |item| {
            match list_item_object(item, note, list_by_id, &HashMap::new()) {
                Value::Object(object) => object,
                _ => Map::new(),
            }
        });

    if let Value::Object(note_properties) = &note.properties {
        for (key, value) in note_properties {
            object.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }

    object.insert("text".to_string(), Value::String(task.text.clone()));
    object.insert("line".to_string(), Value::Number(task.line_number.into()));
    object.insert(
        "path".to_string(),
        Value::String(note.document_path.clone()),
    );
    object
        .entry("lineCount".to_string())
        .or_insert_with(|| Value::Number(1.into()));
    object.entry("section".to_string()).or_insert_with(|| {
        section_link(&note.document_path, task.section_heading.as_deref())
            .map_or(Value::Null, Value::String)
    });
    object.entry("link".to_string()).or_insert_with(|| {
        Value::String(
            section_link(&note.document_path, task.section_heading.as_deref())
                .unwrap_or_else(|| synthetic_file_link(&note.document_path, &note.file_ext)),
        )
    });
    object
        .entry("tags".to_string())
        .or_insert_with(|| json_string_array(note.tags.clone()));
    object
        .entry("outlinks".to_string())
        .or_insert_with(|| json_string_array(note.links.clone()));
    object.entry("parent".to_string()).or_insert(Value::Null);
    object.insert("task".to_string(), Value::Bool(true));
    object.insert(
        "taskSource".to_string(),
        Value::String("inline".to_string()),
    );
    object
        .entry("annotated".to_string())
        .or_insert(Value::Bool(false));
    object.entry("blockId".to_string()).or_insert(Value::Null);

    let status = task.status_char.clone();
    object.insert("status".to_string(), Value::String(status.clone()));
    object.insert(
        "statusName".to_string(),
        Value::String(task.status_name.clone()),
    );
    object.insert(
        "statusType".to_string(),
        Value::String(task.status_type.clone()),
    );
    if let Some(next_symbol) = &task.status_next_symbol {
        object.insert("statusNext".to_string(), Value::String(next_symbol.clone()));
    }
    object.insert("checked".to_string(), Value::Bool(task.checked));
    object.insert("completed".to_string(), Value::Bool(task.completed));
    object.insert(
        "fullyCompleted".to_string(),
        Value::Bool(task_fully_completed(task, task_by_id, task_children)),
    );
    object.insert("visual".to_string(), Value::String(task.text.clone()));

    let children = task_children
        .get(task.id.as_str())
        .map_or_default(|children| {
            children
                .iter()
                .map(|child| task_object(child, note, list_by_id, task_by_id, task_children))
                .collect()
        });
    object.insert("children".to_string(), Value::Array(children));

    for (key, value) in &task.properties {
        object.insert(key.clone(), value.clone());
    }

    inject_task_recurrence_fields(&mut object);

    Value::Object(object)
}

/// `file.lists` as Dataview serializes it, tasks included: 0-based `line`,
/// `list` (the line its list starts on), and `parent` (the parent's line,
/// only when there is one), `blockId` only when set, the item's own fields
/// without overriding built-in keys, and for tasks `status`, `checked`,
/// `completed`, and `fullyCompleted` but no page fields. `position` holds
/// Obsidian's UTF-16 line, column, and offset, and needs the note's
/// `source`; without it, it is null.
#[must_use]
pub fn dataview_list_objects(note: &NoteRecord, source: Option<&str>) -> Vec<Value> {
    dataview_list_values(note, source, false)
}

/// [`dataview_list_objects`] with each item written once: `children` holds
/// the indexes of the child items in the returned list instead of copies of
/// them, so a reader can link the same objects the way Dataview shares them.
/// Scripts get these from [`dataview_lists_json`]; tests compare the two.
#[cfg(test)]
#[must_use]
pub fn dataview_list_objects_by_index(note: &NoteRecord, source: Option<&str>) -> Vec<Value> {
    dataview_list_values(note, source, true)
}

/// [`dataview_list_objects_by_index`] written straight to JSON, as
/// `{"items": [...], "keys": [...]}` where `keys` names every key the items
/// use, in order. Byte for byte what serializing those objects would give,
/// without building them first.
#[must_use]
pub fn dataview_lists_json(note: &NoteRecord, source: Option<&str>) -> String {
    dataview_list_context(note, source, true, |context, items| {
        let entries = items
            .iter()
            .map(|item| context.entries(item))
            .collect::<Vec<_>>();
        let keys = entries
            .iter()
            .flat_map(|entries| entries.iter().map(|(key, _)| *key))
            .collect::<std::collections::BTreeSet<_>>();
        let lists = ListsJson {
            items: entries.iter().map(|entries| ItemJson(entries)).collect(),
            keys,
        };
        serde_json::to_string(&lists).unwrap_or_else(|_| "{\"items\":[],\"keys\":[]}".into())
    })
}

#[derive(serde::Serialize)]
struct ListsJson<'a> {
    items: Vec<ItemJson<'a>>,
    keys: std::collections::BTreeSet<&'a str>,
}

struct ItemJson<'a>(&'a [(&'a str, ListEntry<'a>)]);

impl serde::Serialize for ItemJson<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(key, value)| (key, value)))
    }
}

/// One value of a list item object, borrowed from the note where it can be.
enum ListEntry<'a> {
    Str(&'a str),
    String(String),
    Int(i64),
    Bool(bool),
    Json(&'a Value),
    Strings(&'a [String]),
    /// Children as indexes into the note's items.
    Indexes(Vec<Option<usize>>),
    /// Children written out in full.
    Nested(Vec<Value>),
    /// A position for an item on the given 0-based line, or null.
    Position(Option<ListItemPosition>, i64),
}

impl ListEntry<'_> {
    fn into_value(self) -> Value {
        match self {
            ListEntry::Str(text) => Value::String(text.to_string()),
            ListEntry::String(text) => Value::String(text),
            ListEntry::Int(number) => Value::Number(number.into()),
            ListEntry::Bool(flag) => Value::Bool(flag),
            ListEntry::Json(value) => value.clone(),
            ListEntry::Strings(values) => json_string_array(values.to_vec()),
            ListEntry::Indexes(indexes) => Value::Array(
                indexes
                    .into_iter()
                    .map(|index| index.map_or(Value::Null, |index| Value::Number(index.into())))
                    .collect(),
            ),
            ListEntry::Nested(children) => Value::Array(children),
            ListEntry::Position(position, line) => {
                position.map_or(Value::Null, |position| position.to_json(line))
            }
        }
    }
}

impl serde::Serialize for ListEntry<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            ListEntry::Str(text) => serializer.serialize_str(text),
            ListEntry::String(text) => serializer.serialize_str(text),
            ListEntry::Int(number) => serializer.serialize_i64(*number),
            ListEntry::Bool(flag) => serializer.serialize_bool(*flag),
            ListEntry::Json(value) => value.serialize(serializer),
            ListEntry::Strings(values) => serializer.collect_seq(values.iter()),
            ListEntry::Indexes(indexes) => serializer.collect_seq(indexes.iter()),
            ListEntry::Nested(children) => serializer.collect_seq(children.iter()),
            ListEntry::Position(None, _) => serializer.serialize_unit(),
            // As `ListItemPosition::to_json` gives it, keys sorted.
            ListEntry::Position(Some(position), line) => {
                struct Point(i64, i64, i64);
                impl serde::Serialize for Point {
                    fn serialize<S: serde::Serializer>(
                        &self,
                        serializer: S,
                    ) -> Result<S::Ok, S::Error> {
                        let mut map = serializer.serialize_map(Some(3))?;
                        map.serialize_entry("col", &self.1)?;
                        map.serialize_entry("line", &self.0)?;
                        map.serialize_entry("offset", &self.2)?;
                        map.end()
                    }
                }
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry(
                    "end",
                    &Point(position.end_line, position.end_col, position.end_offset),
                )?;
                map.serialize_entry(
                    "start",
                    &Point(*line, position.start_col, position.start_offset),
                )?;
                map.end()
            }
        }
    }
}

fn dataview_list_values(note: &NoteRecord, source: Option<&str>, by_index: bool) -> Vec<Value> {
    dataview_list_context(note, source, by_index, |context, items| {
        items.iter().map(|item| context.object(item)).collect()
    })
}

/// Runs `write` with the context list item objects are built from and the
/// note's items in order.
fn dataview_list_context<T>(
    note: &NoteRecord,
    source: Option<&str>,
    by_index: bool,
    write: impl FnOnce(&DataviewListContext<'_>, &[&NoteListItemRecord]) -> T,
) -> T {
    let mut items = note.list_items.iter().collect::<Vec<_>>();
    items.sort_by_key(|item| (item.line_number, item.byte_offset));
    let by_id = items
        .iter()
        .map(|item| (item.id.as_str(), *item))
        .collect::<HashMap<_, _>>();
    let tasks = note
        .tasks
        .iter()
        .map(|task| (task.list_item_id.as_str(), task))
        .collect::<HashMap<_, _>>();
    let mut children = HashMap::<&str, Vec<&NoteListItemRecord>>::new();
    for item in &items {
        if let Some(parent) = item.parent_item_id.as_deref() {
            children.entry(parent).or_default().push(item);
        }
    }
    let geometry = if dataview_lists_need_source(note) {
        let index_of = items
            .iter()
            .enumerate()
            .map(|(index, item)| (item.id.as_str(), index))
            .collect::<HashMap<_, _>>();
        let spans = items
            .iter()
            .map(|item| ListItemSpan {
                line: item.line_number - 1,
                line_count: item.line_count,
                parent: item
                    .parent_item_id
                    .as_deref()
                    .and_then(|parent| index_of.get(parent).copied()),
            })
            .collect::<Vec<_>>();
        list_item_geometry(&spans, source)
    } else {
        items
            .iter()
            .map(|item| {
                (
                    item.list_line.unwrap_or(item.line_number - 1),
                    item.position,
                )
            })
            .collect()
    };
    let geometry = items
        .iter()
        .zip(geometry)
        .map(|(item, geometry)| (item.id.as_str(), geometry))
        .collect::<HashMap<_, _>>();
    let indexes = by_index.then(|| {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| (item.id.as_str(), index))
            .collect::<HashMap<_, _>>()
    });
    let context = DataviewListContext {
        note,
        by_id: &by_id,
        tasks: &tasks,
        children: &children,
        geometry: &geometry,
        indexes: indexes.as_ref(),
    };
    write(&context, &items)
}

struct DataviewListContext<'a> {
    note: &'a NoteRecord,
    by_id: &'a HashMap<&'a str, &'a NoteListItemRecord>,
    tasks: &'a HashMap<&'a str, &'a NoteTaskRecord>,
    children: &'a HashMap<&'a str, Vec<&'a NoteListItemRecord>>,
    /// Each item's list start line and position.
    geometry: &'a HashMap<&'a str, (i64, Option<ListItemPosition>)>,
    /// Each item's index in the flat list, when children are written as
    /// indexes.
    indexes: Option<&'a HashMap<&'a str, usize>>,
}

impl<'a> DataviewListContext<'a> {
    fn object(&self, item: &'a NoteListItemRecord) -> Value {
        Value::Object(
            self.entries(item)
                .into_iter()
                .map(|(key, value)| (key.to_string(), value.into_value()))
                .collect(),
        )
    }

    /// The item's keys and values, sorted by key as a JSON object of them
    /// orders them: built-in keys, then the item's (or its task's) own
    /// fields where they take no built-in key, then the task's keys.
    fn entries(&self, item: &'a NoteListItemRecord) -> Vec<(&'a str, ListEntry<'a>)> {
        let note = self.note;
        let line = item.line_number - 1;
        let section = section_link(&note.document_path, item.section_heading.as_deref())
            .unwrap_or_else(|| synthetic_file_link(&note.document_path, &note.file_ext));
        let children = self.children.get(item.id.as_str());
        let children = match self.indexes {
            Some(indexes) => ListEntry::Indexes(children.map_or_default(|children| {
                children
                    .iter()
                    .map(|child| indexes.get(child.id.as_str()).copied())
                    .collect()
            })),
            None => ListEntry::Nested(children.map_or_default(|children| {
                children.iter().map(|child| self.object(child)).collect()
            })),
        };
        let task = self.tasks.get(item.id.as_str()).copied();
        let (list, position) = self
            .geometry
            .get(item.id.as_str())
            .copied()
            .unwrap_or((line, None));

        let mut entries: Vec<(&'a str, ListEntry<'a>)> = vec![
            ("symbol", ListEntry::Str(&item.symbol)),
            ("link", ListEntry::String(list_item_link(note, item))),
            ("section", ListEntry::String(section)),
            ("text", ListEntry::Str(&item.text)),
            ("tags", ListEntry::Strings(&item.tags)),
            ("line", ListEntry::Int(line)),
            ("lineCount", ListEntry::Int(item.line_count)),
            ("list", ListEntry::Int(list)),
            ("outlinks", ListEntry::Strings(&item.outlinks)),
            ("path", ListEntry::Str(&note.document_path)),
            ("children", children),
            ("task", ListEntry::Bool(task.is_some())),
            ("annotated", ListEntry::Bool(item.annotated)),
            ("position", ListEntry::Position(position, line)),
        ];
        if let Some(parent) = item
            .parent_item_id
            .as_deref()
            .and_then(|parent| self.by_id.get(parent))
        {
            entries.push(("parent", ListEntry::Int(parent.line_number - 1)));
        }
        if let Some(block_id) = &item.block_id {
            entries.push(("blockId", ListEntry::Str(block_id)));
        }
        let fields = task.map_or(&item.properties, |task| &task.properties);
        for (key, value) in fields {
            if !entries
                .iter()
                .any(|(existing, _)| *existing == key.as_str())
            {
                entries.push((key.as_str(), ListEntry::Json(value)));
            }
        }
        if let Some(task) = task {
            let mut set = |key: &'a str, value: ListEntry<'a>| match entries
                .iter_mut()
                .find(|(existing, _)| *existing == key)
            {
                Some(entry) => entry.1 = value,
                None => entries.push((key, value)),
            };
            set("status", ListEntry::Str(&task.status_char));
            set("checked", ListEntry::Bool(task.checked));
            set("completed", ListEntry::Bool(task.completed));
            set(
                "fullyCompleted",
                ListEntry::Bool(task.completed && self.descendant_tasks_completed(item)),
            );
            for key in ["created", "due", "completion", "start", "scheduled"] {
                if let Some(value) = task.properties.get(key) {
                    set(key, ListEntry::Json(value));
                }
            }
        }
        entries.sort_unstable_by_key(|(key, _)| *key);
        entries
    }

    fn descendant_tasks_completed(&self, item: &NoteListItemRecord) -> bool {
        self.children.get(item.id.as_str()).is_none_or(|children| {
            children.iter().all(|child| {
                self.tasks
                    .get(child.id.as_str())
                    .is_none_or(|task| task.completed)
                    && self.descendant_tasks_completed(child)
            })
        })
    }
}

/// Whether [`dataview_list_objects`] needs the note's source: some item was
/// indexed before list start lines and positions were stored.
#[must_use]
pub fn dataview_lists_need_source(note: &NoteRecord) -> bool {
    note.list_items.iter().any(|item| item.list_line.is_none())
}

/// A list item as list geometry sees it: its 0-based line, its line count,
/// and its parent's index in the same slice.
pub(crate) struct ListItemSpan {
    pub line: i64,
    pub line_count: i64,
    pub parent: Option<usize>,
}

/// Each item's list (the 0-based line where its run of list items starts)
/// and Obsidian's UTF-16 position, in the order of `spans`. Nested items
/// share their parent's list; a root item continues the previous list when
/// only blank lines (or, without the source, nothing) separate them.
/// Positions need the source and are `None` without it.
pub(crate) fn list_item_geometry(
    spans: &[ListItemSpan],
    source: Option<&str>,
) -> Vec<(i64, Option<ListItemPosition>)> {
    let lines = source.map(SourceLines::new);
    let mut order = (0..spans.len()).collect::<Vec<_>>();
    order.sort_by_key(|&index| spans[index].line);
    let mut lists = vec![None::<i64>; spans.len()];
    let mut current: Option<(i64, i64)> = None;
    for index in order {
        let span = &spans[index];
        let line = span.line;
        let end = line + span.line_count.max(1) - 1;
        let parent_list = span
            .parent
            .and_then(|parent| lists.get(parent).copied().flatten());
        let start = match (parent_list, current) {
            (Some(start), _) => start,
            (None, Some((start, previous_end)))
                if (previous_end + 1..line)
                    .all(|gap| lines.as_ref().is_some_and(|lines| lines.is_blank(gap))) =>
            {
                start
            }
            _ => line,
        };
        lists[index] = Some(start);
        current = Some((
            start,
            current.map_or(end, |(_, previous)| previous.max(end)),
        ));
    }
    spans
        .iter()
        .zip(lists)
        .map(|(span, list)| {
            (
                list.unwrap_or(span.line),
                lines
                    .as_ref()
                    .and_then(|lines| lines.position(span.line, span.line_count)),
            )
        })
        .collect()
}

/// A note's lines with their UTF-16 offsets, as Obsidian positions count.
struct SourceLines<'a> {
    lines: Vec<(&'a str, usize)>,
}

impl<'a> SourceLines<'a> {
    fn new(source: &'a str) -> Self {
        let mut offset = 0;
        let lines = source
            .split('\n')
            .map(|line| {
                let start = offset;
                offset += line.encode_utf16().count() + 1;
                (line.strip_suffix('\r').unwrap_or(line), start)
            })
            .collect();
        Self { lines }
    }

    fn is_blank(&self, line: i64) -> bool {
        usize::try_from(line)
            .ok()
            .and_then(|line| self.lines.get(line))
            .is_some_and(|(text, _)| text.trim().is_empty())
    }

    /// Obsidian's position for a list item: from its marker (after any
    /// indentation and `>` quoting) to the end of its last line.
    fn position(&self, line: i64, line_count: i64) -> Option<ListItemPosition> {
        let at = |line: i64| {
            usize::try_from(line)
                .ok()
                .and_then(|line| self.lines.get(line))
        };
        let end_line = line + line_count.max(1) - 1;
        let ((text, start_offset), (end_text, end_offset)) = (at(line)?, at(end_line)?);
        let col = text
            .chars()
            .take_while(|ch| ch.is_whitespace() || *ch == '>')
            .map(char::len_utf16)
            .sum::<usize>();
        let end_col = end_text.encode_utf16().count();
        let int = |value: usize| i64::try_from(value).unwrap_or(i64::MAX);
        Some(ListItemPosition {
            start_col: int(col),
            start_offset: int(start_offset + col),
            end_line,
            end_col: int(end_col),
            end_offset: int(end_offset + end_col),
        })
    }
}

fn task_fully_completed(
    task: &NoteTaskRecord,
    task_by_id: &HashMap<&str, &NoteTaskRecord>,
    task_children: &HashMap<&str, Vec<&NoteTaskRecord>>,
) -> bool {
    if !task.completed {
        return false;
    }
    task_children.get(task.id.as_str()).is_none_or(|children| {
        children.iter().all(|child| {
            task_by_id
                .get(child.id.as_str())
                .is_some_and(|task| task_fully_completed(task, task_by_id, task_children))
        })
    })
}

fn list_item_link(note: &NoteRecord, item: &NoteListItemRecord) -> String {
    if let Some(block_id) = &item.block_id {
        return format!(
            "[[{}#^{}]]",
            note_link_target(&note.document_path),
            block_id
        );
    }
    section_link(&note.document_path, item.section_heading.as_deref())
        .unwrap_or_else(|| synthetic_file_link(&note.document_path, &note.file_ext))
}

fn section_link(path: &str, heading: Option<&str>) -> Option<String> {
    heading.map(|heading| format!("[[{}#{}]]", note_link_target(path), heading))
}

fn note_link_target(path: &str) -> &str {
    path.strip_suffix(".md").unwrap_or(path)
}

fn folder_for_path(path: &str) -> String {
    path.rfind('/')
        .map_or_else(String::new, |index| path[..index].to_string())
}

fn day_string_for_timestamp(timestamp_ms: i64) -> String {
    let (year, month, day, _, _, _, _) = date_components(timestamp_ms);
    format!("{year:04}-{month:02}-{day:02}")
}

fn expand_explicit_tags(tags: &[String]) -> Vec<String> {
    let mut expanded = Vec::new();
    let mut seen = HashSet::new();

    for tag in tags {
        let Some(without_hash) = tag.strip_prefix('#') else {
            if seen.insert(tag.clone()) {
                expanded.push(tag.clone());
            }
            continue;
        };
        let mut prefix = String::new();
        for segment in without_hash.split('/') {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(segment);
            let expanded_tag = format!("#{prefix}");
            if seen.insert(expanded_tag.clone()) {
                expanded.push(expanded_tag);
            }
        }
    }

    expanded
}

fn resolve_file_day(note: &NoteRecord) -> Option<String> {
    note.periodic_date
        .clone()
        .or_else(|| filename_day(&note.file_name))
        .or_else(|| frontmatter_day(&note.frontmatter))
}

fn filename_day(file_name: &str) -> Option<String> {
    if matches_iso_date(file_name) {
        return Some(file_name.to_string());
    }
    if file_name.len() == 8 && file_name.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(format!(
            "{}-{}-{}",
            &file_name[0..4],
            &file_name[4..6],
            &file_name[6..8]
        ));
    }
    None
}

fn frontmatter_day(frontmatter: &Value) -> Option<String> {
    let Value::Object(object) = frontmatter else {
        return None;
    };
    object.iter().find_map(|(key, value)| {
        if !key.eq_ignore_ascii_case("date") {
            return None;
        }
        match value {
            Value::String(text) => normalize_day_like_value(text),
            _ => None,
        }
    })
}

fn normalize_day_like_value(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if matches_iso_date(trimmed) {
        return Some(trimmed.to_string());
    }
    if let Some((date, _)) = trimmed.split_once('T') {
        if matches_iso_date(date) {
            return Some(date.to_string());
        }
    }
    None
}

fn matches_iso_date(value: &str) -> bool {
    value.len() == 10
        && value.as_bytes()[4] == b'-'
        && value.as_bytes()[7] == b'-'
        && value
            .bytes()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note_record() -> NoteRecord {
        NoteRecord {
            bindings: Vec::new(),
            relationships: Vec::new(),
            derived: crate::properties::NoteDerived::default(),
            document_id: "note-id".to_string(),
            document_path: "projects/2026-04-18-note.md".to_string(),
            file_name: "2026-04-18-note".to_string(),
            file_ext: "md".to_string(),
            file_mtime: 1_700_000_000_000,
            file_ctime: 1_600_000_000_000,
            file_size: 1234,
            properties: serde_json::json!({"status": "done", "reviewed": true}),
            tags: vec!["#project/alpha".to_string()],
            links: vec!["[[Other]]".to_string()],
            body_links: Vec::new(),
            starred: false,
            inlinks: vec!["[[Home]]".to_string()],
            aliases: vec!["Sprint Note".to_string()],
            frontmatter: serde_json::json!({"Date": "2026-04-18"}),
            periodic_type: None,
            periodic_date: None,
            list_items: vec![],
            tasks: vec![],
            raw_inline_expressions: vec![],
            inline_expressions: vec![],
            property_order: Vec::new(),
        }
    }

    #[test]
    fn expands_hierarchical_tags_for_file_tags() {
        assert_eq!(
            expand_explicit_tags(&["#project/alpha/beta".to_string(), "#project".to_string()]),
            vec![
                "#project".to_string(),
                "#project/alpha".to_string(),
                "#project/alpha/beta".to_string(),
            ]
        );
    }

    #[test]
    fn resolves_core_file_namespace_fields() {
        let note = note_record();

        assert_eq!(
            FileMetadataResolver::field(&note, "path"),
            Value::String("projects/2026-04-18-note.md".to_string())
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "name"),
            Value::String("2026-04-18-note".to_string())
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "basename"),
            Value::String("2026-04-18-note".to_string())
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "ext"),
            Value::String("md".to_string())
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "folder"),
            Value::String("projects".to_string())
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "link"),
            Value::String("[[projects/2026-04-18-note]]".to_string())
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "size"),
            serde_json::json!(1234)
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "mtime"),
            serde_json::json!(1_700_000_000_000_i64)
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "ctime"),
            serde_json::json!(1_600_000_000_000_i64)
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "mday"),
            Value::String("2023-11-14".to_string())
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "cday"),
            Value::String("2020-09-13".to_string())
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "tags"),
            serde_json::json!(["#project", "#project/alpha"])
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "etags"),
            serde_json::json!(["#project/alpha"])
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "outlinks"),
            serde_json::json!(["[[Other]]"])
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "links"),
            serde_json::json!(["[[Other]]"])
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "inlinks"),
            serde_json::json!(["[[Home]]"])
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "aliases"),
            serde_json::json!(["Sprint Note"])
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "frontmatter"),
            serde_json::json!({"Date": "2026-04-18"})
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "properties"),
            serde_json::json!({"status": "done", "reviewed": true})
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "day"),
            Value::String("2026-04-18".to_string())
        );
        assert_eq!(
            FileMetadataResolver::field(&note, "starred"),
            Value::Bool(false)
        );
    }

    #[test]
    fn falls_back_to_frontmatter_date_for_file_day() {
        let mut note = note_record();
        note.file_name = "meeting-notes".to_string();

        assert_eq!(
            FileMetadataResolver::field(&note, "day"),
            Value::String("2026-04-18".to_string())
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn resolves_task_and_list_metadata() {
        let mut note = note_record();
        note.list_items = vec![
            NoteListItemRecord {
                id: "list-1".to_string(),
                text: "Parent item [kind:: note]".to_string(),
                tags: vec![],
                outlinks: vec![],
                line_number: 10,
                line_count: 1,
                byte_offset: 100,
                section_heading: Some("Lists".to_string()),
                parent_item_id: None,
                is_task: false,
                block_id: None,
                annotated: true,
                symbol: "-".to_string(),
                properties: Map::new(),
                list_line: None,
                position: None,
            },
            NoteListItemRecord {
                id: "list-2".to_string(),
                text: "Nested task [[Other]] #project ^child".to_string(),
                tags: vec!["#project".to_string()],
                outlinks: vec!["[[Other]]".to_string()],
                line_number: 11,
                line_count: 1,
                byte_offset: 120,
                section_heading: Some("Lists".to_string()),
                parent_item_id: Some("list-1".to_string()),
                is_task: true,
                block_id: Some("child".to_string()),
                annotated: false,
                symbol: "-".to_string(),
                properties: Map::new(),
                list_line: None,
                position: None,
            },
        ];
        note.tasks = vec![NoteTaskRecord {
            id: "task-1".to_string(),
            list_item_id: "list-2".to_string(),
            status_char: "x".to_string(),
            status_name: "Done".to_string(),
            status_type: "DONE".to_string(),
            status_next_symbol: Some(" ".to_string()),
            checked: true,
            completed: true,
            text: "Nested task [[Other]] #project ^child".to_string(),
            byte_offset: 120,
            parent_task_id: None,
            section_heading: Some("Lists".to_string()),
            line_number: 11,
            properties: serde_json::Map::from_iter([
                ("due".to_string(), Value::String("2026-04-18".to_string())),
                (
                    "repeat".to_string(),
                    Value::String("every month on the 15th".to_string()),
                ),
                (
                    "scheduled".to_string(),
                    Value::String("2026-02-15".to_string()),
                ),
            ]),
        }];

        let lists = FileMetadataResolver::field(&note, "lists");
        let lists = lists.as_array().expect("lists should be an array");
        assert_eq!(lists.len(), 2);
        assert_eq!(lists[0]["line"], Value::Number(10.into()));
        assert_eq!(lists[0]["annotated"], Value::Bool(true));
        assert_eq!(lists[0]["children"][0]["line"], Value::Number(11.into()));
        assert_eq!(
            lists[1]["link"],
            Value::String("[[projects/2026-04-18-note#^child]]".to_string())
        );
        assert_eq!(lists[1]["tags"], serde_json::json!(["#project"]));
        assert_eq!(lists[1]["outlinks"], serde_json::json!(["[[Other]]"]));

        let tasks = FileMetadataResolver::field(&note, "tasks");
        let tasks = tasks.as_array().expect("tasks should be an array");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["status"], Value::String("x".to_string()));
        assert_eq!(tasks[0]["statusName"], Value::String("Done".to_string()));
        assert_eq!(tasks[0]["statusType"], Value::String("DONE".to_string()));
        assert_eq!(tasks[0]["statusNext"], Value::String(" ".to_string()));
        assert_eq!(tasks[0]["checked"], Value::Bool(true));
        assert_eq!(tasks[0]["completed"], Value::Bool(true));
        assert_eq!(tasks[0]["fullyCompleted"], Value::Bool(true));
        assert_eq!(tasks[0]["taskSource"], Value::String("inline".to_string()));
        assert_eq!(tasks[0]["visual"], tasks[0]["text"]);
        assert_eq!(tasks[0]["due"], Value::String("2026-04-18".to_string()));
        assert_eq!(tasks[0]["reviewed"], Value::Bool(true));
        assert_eq!(
            tasks[0]["recurrence"],
            Value::String("every month on the 15th".to_string())
        );
        assert_eq!(
            tasks[0]["recurrenceRule"],
            Value::String("FREQ=MONTHLY;INTERVAL=1;BYMONTHDAY=15".to_string())
        );
        assert_eq!(tasks[0]["recurrenceMonthDay"], Value::Number(15.into()));
        assert_eq!(
            tasks[0]["recurrenceAnchor"],
            Value::String("2026-02-15".to_string())
        );
    }

    fn dataview_list_item(
        id: &str,
        line: i64,
        parent: Option<&str>,
        task: bool,
    ) -> NoteListItemRecord {
        NoteListItemRecord {
            id: id.to_string(),
            text: format!("item {id}"),
            tags: vec![],
            outlinks: vec![],
            line_number: line,
            line_count: 1,
            byte_offset: 0,
            section_heading: Some("Lists".to_string()),
            parent_item_id: parent.map(str::to_string),
            is_task: task,
            block_id: None,
            annotated: false,
            symbol: "-".to_string(),
            properties: Map::new(),
            list_line: None,
            position: None,
        }
    }

    fn dataview_task(id: &str, item: &str, line: i64, status: &str) -> NoteTaskRecord {
        NoteTaskRecord {
            id: id.to_string(),
            list_item_id: item.to_string(),
            status_char: status.to_string(),
            status_name: String::new(),
            status_type: String::new(),
            status_next_symbol: None,
            checked: status != " ",
            completed: status == "x",
            text: String::new(),
            byte_offset: 0,
            parent_task_id: None,
            section_heading: Some("Lists".to_string()),
            line_number: line,
            properties: Map::new(),
        }
    }

    const DATAVIEW_LIST_SOURCE: &str = concat!(
        "# Lists\n",
        "- Plain [kind:: note] 🎉\n",
        "\t- [x] Done ^done\n",
        "\t\t- [ ] Open [due:: 2026-04-01]\n",
        "\n",
        "- After blank\n",
        "Paragraph\n",
        "- New list\n",
    );

    /// The note behind [`DATAVIEW_LIST_SOURCE`].
    fn dataview_list_note() -> NoteRecord {
        let mut note = note_record();
        let mut plain = dataview_list_item("a", 2, None, false);
        plain.properties = Map::from_iter([
            ("kind".to_string(), Value::String("note".to_string())),
            (
                "text".to_string(),
                Value::String("not the text".to_string()),
            ),
        ]);
        let mut done = dataview_list_item("b", 3, Some("a"), true);
        done.block_id = Some("done".to_string());
        note.list_items = vec![
            plain,
            done,
            dataview_list_item("c", 4, Some("b"), true),
            dataview_list_item("d", 6, None, false),
            dataview_list_item("e", 8, None, false),
        ];
        let mut open = dataview_task("t2", "c", 4, " ");
        open.properties =
            Map::from_iter([("due".to_string(), Value::String("2026-04-01".to_string()))]);
        note.tasks = vec![dataview_task("t1", "b", 3, "x"), open];
        note
    }

    #[test]
    fn dataview_list_objects_follow_dataview_serialization() {
        let items = dataview_list_objects(&dataview_list_note(), Some(DATAVIEW_LIST_SOURCE));
        assert_eq!(items.len(), 5);
        let plain = &items[0];
        assert_eq!(plain["line"], 1);
        assert_eq!(plain["list"], 1);
        assert_eq!(plain["section"], "[[projects/2026-04-18-note#Lists]]");
        assert_eq!(plain["kind"], "note");
        assert_eq!(plain["text"], "item a");
        assert_eq!(plain["task"], false);
        assert!(plain.get("parent").is_none());
        assert!(plain.get("blockId").is_none());
        assert!(plain.get("status").is_none());
        assert_eq!(plain["children"][0]["line"], 2);

        let done = &items[1];
        assert_eq!(done["parent"], 1);
        assert_eq!(done["blockId"], "done");
        assert_eq!(done["link"], "[[projects/2026-04-18-note#^done]]");
        assert_eq!(done["status"], "x");
        assert_eq!(done["completed"], true);
        // Its open subtask keeps it from being fully completed.
        assert_eq!(done["fullyCompleted"], false);
        // Tasks carry their own fields but not the page's.
        assert!(done.get("reviewed").is_none());
        assert!(done.get("statusName").is_none());
        assert_eq!(items[2]["due"], "2026-04-01");
        assert_eq!(items[2]["checked"], false);

        // A blank line continues a list; other text starts a new one.
        assert_eq!(items[3]["list"], 1);
        assert_eq!(items[4]["list"], 7);
    }

    #[test]
    fn dataview_list_objects_by_index_write_each_item_once() {
        let note = dataview_list_note();
        let nested = dataview_list_objects(&note, Some(DATAVIEW_LIST_SOURCE));
        let flat = dataview_list_objects_by_index(&note, Some(DATAVIEW_LIST_SOURCE));
        assert_eq!(flat.len(), nested.len());
        for (flat, nested) in flat.iter().zip(&nested) {
            let children = flat["children"].as_array().expect("children");
            assert_eq!(
                children.len(),
                nested["children"].as_array().expect("children").len()
            );
            for (index, child) in children.iter().zip(nested["children"].as_array().unwrap()) {
                let index = usize::try_from(index.as_u64().expect("an index")).unwrap();
                assert_eq!(
                    flat_without_children(&flat_items(&note)[index]),
                    flat_without_children(child)
                );
            }
            assert_eq!(flat_without_children(flat), flat_without_children(nested));
        }
        assert_eq!(flat[0]["children"], serde_json::json!([1]));
    }

    #[test]
    fn dataview_lists_json_writes_the_objects_byte_for_byte() {
        let mut note = dataview_list_note();
        // A task field named like a key the task sets, and nested values.
        note.tasks[0].properties = Map::from_iter([
            ("status".to_string(), Value::String("field".to_string())),
            (
                "start".to_string(),
                serde_json::json!({"b": [1, 2.5], "a": null}),
            ),
            (
                "ünïcode \"key\"".to_string(),
                Value::String("line\nbreak".to_string()),
            ),
        ]);
        note.list_items[3].tags = vec!["#a".to_string(), "#b/c".to_string()];
        note.list_items[3].outlinks = vec!["[[Other|shown]]".to_string()];
        for source in [Some(DATAVIEW_LIST_SOURCE), None] {
            let items = dataview_list_objects_by_index(&note, source);
            let keys = items
                .iter()
                .filter_map(Value::as_object)
                .flat_map(Map::keys)
                .collect::<std::collections::BTreeSet<_>>();
            let expected = serde_json::to_string(&serde_json::json!({
                "items": items,
                "keys": keys,
            }))
            .unwrap();
            assert_eq!(dataview_lists_json(&note, source), expected);
        }
        let empty = note_record();
        assert_eq!(
            dataview_lists_json(&empty, None),
            r#"{"items":[],"keys":[]}"#
        );
    }

    fn flat_items(note: &NoteRecord) -> Vec<Value> {
        dataview_list_objects(note, Some(DATAVIEW_LIST_SOURCE))
    }

    fn flat_without_children(item: &Value) -> Value {
        let mut item = item.clone();
        item.as_object_mut().expect("an object").remove("children");
        item
    }

    #[test]
    fn dataview_list_positions_count_utf16_from_the_source() {
        let note = dataview_list_note();
        let items = dataview_list_objects(&note, Some(DATAVIEW_LIST_SOURCE));
        assert_eq!(
            items[0]["position"],
            serde_json::json!({
                "start": { "line": 1, "col": 0, "offset": 8 },
                "end": { "line": 1, "col": 24, "offset": 32 },
            })
        );
        assert_eq!(
            items[1]["position"]["start"],
            serde_json::json!({ "line": 2, "col": 1, "offset": 34 })
        );

        let without_source = dataview_list_objects(&note, None);
        assert!(without_source[0]["position"].is_null());
        assert_eq!(without_source[3]["list"], 5);
    }

    #[test]
    fn stored_list_geometry_needs_no_source() {
        let mut note = dataview_list_note();
        assert!(dataview_lists_need_source(&note));
        let from_source = dataview_list_objects(&note, Some(DATAVIEW_LIST_SOURCE));
        let mut sorted = note.list_items.iter().collect::<Vec<_>>();
        sorted.sort_by_key(|item| item.line_number);
        let index_of = sorted
            .iter()
            .enumerate()
            .map(|(index, item)| (item.id.clone(), index))
            .collect::<HashMap<_, _>>();
        let spans = sorted
            .iter()
            .map(|item| ListItemSpan {
                line: item.line_number - 1,
                line_count: item.line_count,
                parent: item
                    .parent_item_id
                    .as_ref()
                    .and_then(|parent| index_of.get(parent).copied()),
            })
            .collect::<Vec<_>>();
        let geometry = list_item_geometry(&spans, Some(DATAVIEW_LIST_SOURCE));
        let stored = sorted
            .iter()
            .zip(&geometry)
            .map(|(item, geometry)| (item.id.clone(), *geometry))
            .collect::<HashMap<_, _>>();
        for item in &mut note.list_items {
            let (list, position) = stored[&item.id];
            item.list_line = Some(list);
            item.position = position;
        }
        assert!(!dataview_lists_need_source(&note));
        assert_eq!(dataview_list_objects(&note, None), from_source);
    }

    #[test]
    fn fully_completed_uses_precomputed_completion_flags() {
        let mut note = note_record();
        note.list_items = vec![
            NoteListItemRecord {
                id: "list-parent".to_string(),
                text: "Parent task".to_string(),
                tags: vec![],
                outlinks: vec![],
                line_number: 10,
                line_count: 1,
                byte_offset: 100,
                section_heading: Some("Lists".to_string()),
                parent_item_id: None,
                is_task: true,
                block_id: None,
                annotated: false,
                symbol: "-".to_string(),
                properties: Map::new(),
                list_line: None,
                position: None,
            },
            NoteListItemRecord {
                id: "list-child".to_string(),
                text: "Child task".to_string(),
                tags: vec![],
                outlinks: vec![],
                line_number: 11,
                line_count: 1,
                byte_offset: 120,
                section_heading: Some("Lists".to_string()),
                parent_item_id: Some("list-parent".to_string()),
                is_task: true,
                block_id: None,
                annotated: false,
                symbol: "-".to_string(),
                properties: Map::new(),
                list_line: None,
                position: None,
            },
        ];
        note.tasks = vec![
            NoteTaskRecord {
                id: "task-parent".to_string(),
                list_item_id: "list-parent".to_string(),
                status_char: "v".to_string(),
                status_name: "Done".to_string(),
                status_type: "DONE".to_string(),
                status_next_symbol: None,
                checked: true,
                completed: true,
                text: "Parent task".to_string(),
                byte_offset: 100,
                parent_task_id: None,
                section_heading: Some("Lists".to_string()),
                line_number: 10,
                properties: serde_json::Map::new(),
            },
            NoteTaskRecord {
                id: "task-child".to_string(),
                list_item_id: "list-child".to_string(),
                status_char: "v".to_string(),
                status_name: "Done".to_string(),
                status_type: "DONE".to_string(),
                status_next_symbol: None,
                checked: true,
                completed: true,
                text: "Child task".to_string(),
                byte_offset: 120,
                parent_task_id: Some("task-parent".to_string()),
                section_heading: Some("Lists".to_string()),
                line_number: 11,
                properties: serde_json::Map::new(),
            },
        ];

        let tasks = FileMetadataResolver::field(&note, "tasks");
        let tasks = tasks.as_array().expect("tasks should be an array");
        assert_eq!(tasks[0]["status"], Value::String("v".to_string()));
        assert_eq!(tasks[0]["completed"], Value::Bool(true));
        assert_eq!(tasks[0]["fullyCompleted"], Value::Bool(true));
    }
}
