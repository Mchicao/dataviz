use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

pub fn contents(root: &Path) -> Value {
    fn visit(root: &Path, dir: &Path, files: &mut Value) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, files);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .replace('\\', "/");
                files[relative] = Value::String(fs::read_to_string(path).unwrap());
            }
        }
    }
    let mut files = serde_json::json!({});
    visit(root, root, &mut files);
    files
}

pub fn write(base: &Path, name: &str, files: &Value) -> PathBuf {
    fn relative(name: &str) -> &Path {
        let path = Path::new(name);
        assert!(!name.is_empty() && path.components().all(|c| matches!(c, Component::Normal(_))));
        path
    }
    let root = base.join(relative(name));
    fs::create_dir(&root).unwrap();
    for (name, text) in files.as_object().unwrap() {
        let path = root.join(relative(name));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text.as_str().unwrap()).unwrap();
    }
    root
}

pub fn read_model(root: &Path) -> Result<Value, String> {
    let folder = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|kind| kind == "SemanticModel"))
        .unwrap();
    let model = pbir_importer::read_semantic_model(&folder).map_err(|error| error.to_string())?;
    Ok(json!({"root": {
        "kind": "document", "origin_tag": "pbip", "name": "demo", "attributes": {},
        "children": [model],
    }}))
}
