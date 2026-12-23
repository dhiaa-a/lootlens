//! Gives the program its icon and name in Windows.
fn main() {
    println!("cargo:rerun-if-changed=../installer/lootlens.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../installer/lootlens.ico").set("ProductName", "LootLens").set("FileDescription", "LootLens: Path of Exile 2 loot prices");
    if let Err(e) = res.compile() {
        println!("cargo:warning=no icon in the program: {e}");
    }
}
