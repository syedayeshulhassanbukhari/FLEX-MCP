//! Puts our own modules into the original Studio plugin, which stays untouched in assets/:
//! plugin/*.luau replace scripts of the original, plugin/added/*.luau are new ones.

use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=plugin");
    println!("cargo:rerun-if-changed=assets/MCPPlugin.rbxmx");
    let mut model = fs::read_to_string("assets/MCPPlugin.rbxmx").expect("the original plugin");
    for (name, _) in scripts("plugin/added") {
        // Next to the other modules, with an empty text that is filled in below.
        let beside = model.find("<string name=\"Name\">Recording</string>").and_then(|at| model[..at].rfind("<Item ")).expect("the original's modules");
        model.insert_str(beside, &format!("<Item class=\"ModuleScript\" referent=\"added-{name}\"><Properties><string name=\"Name\">{name}</string><string name=\"Source\"><![CDATA[]]></string></Properties></Item>\n"));
    }
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let version = version.strip_suffix(".0").unwrap_or(&version); // 1.0.0 is shown as 1.0
    for (name, source) in scripts("plugin").into_iter().chain(scripts("plugin/added")) {
        assert!(!source.contains("]]>"), "{name}: \"]]>\" would end the text inside the model file");
        let tag = format!("<string name=\"Name\">{name}</string>");
        assert_eq!(model.matches(&tag).count(), 1, "{name} must name exactly one script of the original plugin");
        let from = model.find(&tag).unwrap();
        let start = from + model[from..].find("<![CDATA[").expect("a script") + 9;
        let end = start + model[start..].find("]]>").expect("the end of the script");
        model.replace_range(start..end, &source.replace("\r\n", "\n").replace("FLEX_VERSION", version));
    }
    fs::write(Path::new(&env::var("OUT_DIR").unwrap()).join("MCPPlugin.rbxmx"), model).expect("the finished plugin");
}

/// The name and the text of each script in a folder.
fn scripts(folder: &str) -> Vec<(String, String)> {
    let files = fs::read_dir(folder).expect("the plugin folder").map(|file| file.expect("a readable folder").path());
    files.filter(|path| path.extension().is_some_and(|e| e == "luau")).map(|path| (path.file_stem().unwrap().to_str().unwrap().into(), fs::read_to_string(&path).expect("a text file"))).collect()
}
