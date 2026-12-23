gg_diag::codes! {
    /// `gg-cook` was given arguments it doesn't take.
    COOK_ARGS = "cook.args";
    /// A file under the asset root, or one the package takes, can't be read.
    COOK_UNREAD = "cook.unread";
    /// A texture doesn't compress, or doesn't go into KTX2.
    COOK_UNCOMPRESSED = "cook.uncompressed";
    /// The start scene isn't among what the package holds.
    COOK_NO_START = "cook.no_start";
    /// The UIs' theme that the manifest names isn't among what the package holds.
    COOK_NO_THEME = "cook.no_theme";
    /// Several names in scenes, prefabs, UIs, themes or the manifest lead to nothing in the package.
    COOK_MISSING = "cook.missing";
    /// Scenes name files that the fetch list gives and nobody fetched.
    COOK_UNFETCHED = "cook.unfetched";
    /// Assets have no ID file, and nothing names their paths.
    COOK_UNNAMED = "cook.unnamed";
    /// Scripts or scenes write what may name assets that the package doesn't hold.
    COOK_UNSURE = "cook.unsure";
    /// The package left out images that only models name.
    COOK_MODEL_IMAGES = "cook.model_images";
    /// The package left out Luau modules that only `.model` files require.
    COOK_MODEL_MODULES = "cook.model_modules";
    /// A bake's sheets or their description can't be written.
    COOK_WRITE = "cook.write";
}
