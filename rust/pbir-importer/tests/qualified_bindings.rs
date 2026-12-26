mod canonical;
mod fixtures;
mod golden;
mod runtime;

use pbir_importer::compiler::{compile, compile_imported};
use pbir_importer::import_source_ast;
use serde_json::{Value, json};

#[test]
fn qualified_imports_compile_through_both_durable_implementations_without_losing_owner() {
    let scratch = tempfile::tempdir().unwrap();
    let qualified = golden::load("qualified");
    for (key, owner, region) in [
        ("east", "East", "Region"),
        ("dotted", "East.Side", "Geo.Region"),
    ] {
        let case = &qualified[key];
        let source = fixtures::write(scratch.path(), key, &case["files"]);
        let ast = import_source_ast(&source, scratch.path()).unwrap();
        canonical::assert_ast(&ast, case);
        let compiled = compile_imported(&ast).unwrap();
        assert_eq!(compiled, case["expected"]);
        let durable = compile(
            &case["model"],
            Some(&case["presentation"]),
            Some(&case["interaction"]),
            "power_bi",
        )
        .unwrap();
        assert_eq!(durable, case["expected"]);
        let columns = json!([region, "Amount"]);
        let dataset = json!([
            [{"type":"string","value":"North"}, {"type":"int","value":"1"}],
            [{"type":"string","value":"North"}, {"type":"int","value":"2"}],
            [{"type":"string","value":"South"}, {"type":"int","value":"5"}]
        ]);
        let region_key = format!("{owner}.{region}");
        for plan in [&compiled, &durable] {
            let query = &plan["body"]["visuals"][0]["query"];
            assert_eq!(query["from_datasource"], owner);
            let rows = runtime::execute(&case["model"], query, &columns, &dataset).unwrap();
            let actual: Vec<Value> = rows
                .as_array()
                .unwrap()
                .iter()
                .map(|row| json!([row[&region_key], row["Total"]]))
                .collect();
            assert_eq!(Value::Array(actual), json!([["South", 5], ["North", 3]]));
        }
        assert_eq!(fixtures::contents(&source), case["files"]);
    }
}

#[test]
fn native_importer_refuses_collision_and_malformed_identity_corpus() {
    let scratch = tempfile::tempdir().unwrap();
    let collisions = golden::load("collisions");
    for (name, files) in collisions.as_object().unwrap() {
        let path = fixtures::write(scratch.path(), name, files);
        let error = import_source_ast(&path, scratch.path())
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("Unsupported PBIR projection"),
            "{name}: {error}"
        );
        assert_eq!(fixtures::contents(&path), *files);
    }
}

#[test]
fn native_and_durable_compilers_keep_mixed_sources_blocked() {
    let scratch = tempfile::tempdir().unwrap();
    let qualified = golden::load("qualified");
    let case = &qualified["mixed"];
    let source = fixtures::write(scratch.path(), "mixed", &case["files"]);
    let ast = import_source_ast(&source, scratch.path()).unwrap();
    canonical::assert_ast(&ast, case);
    for plan in [
        compile_imported(&ast).unwrap(),
        compile(
            &case["model"],
            Some(&case["presentation"]),
            Some(&case["interaction"]),
            "power_bi",
        )
        .unwrap(),
    ] {
        assert!(plan["body"]["visuals"][0]["query"].is_null());
        assert_eq!(plan, case["expected"]);
    }
    assert_eq!(fixtures::contents(&source), case["files"]);
}

#[test]
fn standalone_compiler_bridge_refuses_malformed_physical_sources() {
    let scratch = tempfile::tempdir().unwrap();
    let qualified = golden::load("qualified");
    let source = fixtures::write(scratch.path(), "east", &qualified["east"]["files"]);
    let ast = import_source_ast(&source, scratch.path()).unwrap();
    for source_ref in [
        json!({}),
        json!({"Source": "e"}),
        json!({"Entity": "East", "Schema": "extra"}),
        json!({"Entity": "east"}),
        json!({"Entity": "'East'"}),
        json!({"Entity": "Missing"}),
    ] {
        let mut invalid = ast.clone();
        let visual =
            &mut invalid["root"]["children"][1]["children"][0]["children"][0]["raw_payload"];
        visual.as_object_mut().unwrap().remove("config");
        visual["visual"]["query"]["queryState"]["Category"]["projections"][0]["field"]["Column"]
            ["Expression"]["SourceRef"] = source_ref;
        let error = compile_imported(&invalid).unwrap_err().to_string();
        assert!(error.starts_with("Unsupported PBIR projection"), "{error}");
    }
}
