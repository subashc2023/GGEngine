gg_diag::codes! {
    /// The editor opened a project, in the folder `dir` names.
    EDITOR_PROJECT = "editor.project";
    /// The projects the hub keeps per user can't be read or saved.
    EDITOR_PROJECTS = "editor.projects";
    /// A project's kept unsaved edits can't be read to be recovered, or removed to be discarded.
    EDITOR_RECOVERY = "editor.recovery";
    /// `gg run` didn't end in time after the editor's end, or can't be waited for.
    EDITOR_RUN = "editor.run";
    /// A scene saved under a name without `.ron` would replace the file with it added, so it isn't.
    EDITOR_SCENE_EXISTS = "editor.scene_exists";
    /// Where the toolbar was, kept per user, can't be read or saved.
    EDITOR_TOOLBAR = "editor.toolbar";
    /// A folder of assets or scenes can't be listed.
    EDITOR_UNLISTED_FOLDER = "editor.unlisted_folder";
    /// A tile sheet can't be read or decoded, so the tile painter shows none of its tiles.
    EDITOR_UNREAD_SHEET = "editor.unread_sheet";
    /// The system's program that shows or opens a file can't be run, or failed.
    EDITOR_SHELL_FAILED = "editor.shell_failed";
    /// A sound can't be decoded into a spectrogram, to show or to compare with.
    EDITOR_NO_SPECTROGRAM = "editor.no_spectrogram";
    /// A sound's file can't be read again, or the editor can't write a sound it made or changed.
    EDITOR_SOUND_FILE = "editor.sound_file";
    /// Painting strokes onto a sound panicked.
    EDITOR_NO_PAINT = "editor.no_paint";
    /// A recording can't start, or its microphone failed or gave no sound.
    EDITOR_NO_MICROPHONE = "editor.no_microphone";
    /// How old the game's frames were as the editor showed them, and how long their copies took.
    EDITOR_VIEW = "editor.view";
    /// The thread that draws asset thumbnails couldn't start, so assets show placeholders instead.
    EDITOR_NO_THUMBNAILS = "editor.no_thumbnails";
    /// The game dropped log events before the editor read them, or a line was too long to keep.
    EDITOR_LOGS_MISSED = "editor.logs_missed";
}
