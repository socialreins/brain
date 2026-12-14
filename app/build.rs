fn main() {
    // Cargo does not see a migration file that is added or deleted on its own.
    println!("cargo::rerun-if-changed=database/migrations");
}
