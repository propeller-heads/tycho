use anyhow::{Ok, Result};
use substreams_ethereum::Abigen;

// Bindings for the two simple events the modules decode with match_and_decode. The pair's
// tick-naming events are decoded by position in `ticks.rs`: several carry a struct of more than
// 12 fields, and Abigen derives Debug and PartialEq on tuples, which Rust implements up to 12.
fn main() -> Result<(), anyhow::Error> {
    Abigen::new("UniPoolFactory", "abi/UniPoolFactory.json")?
        .generate()?
        .write_to_file("src/abi/unipool_factory.rs")?;
    Abigen::new("UpgradeableBeacon", "abi/UpgradeableBeacon.json")?
        .generate()?
        .write_to_file("src/abi/upgradeable_beacon.rs")?;
    Ok(())
}
