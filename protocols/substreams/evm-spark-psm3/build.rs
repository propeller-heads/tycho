use anyhow::Result;
use std::{fs, io::Write};
use substreams_ethereum::Abigen;

fn main() -> Result<()> {
    let abi_folder = "abi";
    let output_folder = "src/abi";

    let abis = fs::read_dir(abi_folder)?;

    let mut files = abis.collect::<Result<Vec<_>, _>>()?;

    // Sort the files by their name
    files.sort_by_key(|a| a.file_name());

    let mut mod_rs_content = String::new();
    mod_rs_content.push_str("#![allow(clippy::all)]\n");

    for file in files {
        let file_name = file.file_name();
        let file_name = file_name.to_string_lossy();

        if !file_name.ends_with(".json") {
            continue;
        }

        let contract_name = file_name.split('.').next().unwrap();

        let input_path = format!("{abi_folder}/{file_name}");
        let output_path = format!("{output_folder}/{contract_name}.rs");

        mod_rs_content.push_str(&format!("pub mod {contract_name};\n"));

        if std::path::Path::new(&output_path).exists() {
            continue;
        }

        Abigen::new(contract_name, &input_path)?
            .generate()?
            .write_to_file(&output_path)?;
        // Replace Abigen's `.as_ref()` topic comparison with `.as_slice()`. With
        // `alloy-primitives` in the dependencies, `Vec<u8>: AsRef<_>` has several impls and
        // `.as_ref()` fails to compile (E0283). Drop this once Abigen emits `.as_slice()` or the
        // package no longer depends on `alloy-primitives`.
        const GENERATED: &str = "expect(\"bounds already checked\").as_ref()";
        let code = fs::read_to_string(&output_path)?;
        anyhow::ensure!(
            code.contains(GENERATED),
            "{output_path}: Abigen no longer emits `{GENERATED}`; revisit the patch in build.rs"
        );
        let code = code.replace(GENERATED, "expect(\"bounds already checked\").as_slice()");
        fs::write(&output_path, code)?;
    }

    let mod_rs_path = format!("{output_folder}/mod.rs");
    let mut mod_rs_file = fs::File::create(mod_rs_path)?;

    mod_rs_file.write_all(mod_rs_content.as_bytes())?;

    Ok(())
}
