fn main() {
    embed_resource::compile("embed_resources.rc", embed_resource::NONE)
        .manifest_required()
        .expect("Failed to embed Windows manifest and icon");
}
