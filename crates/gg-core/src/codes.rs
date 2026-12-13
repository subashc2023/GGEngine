gg_diag::codes! {
    /// `RUST_LOG` isn't a filter, so the default filter applies.
    LOG_FILTER = "log.filter";
    /// The run can't create its JSON log's file, so only the console and the events in memory log.
    LOG_FILE = "log.file";
    /// The JSON log's file is full, so later events go only to the console and to memory.
    LOG_FULL = "log.full";
    /// A thread panicked: where, on which thread, its frames and its backtrace.
    LOG_PANIC = "log.panic";
    /// A script saved and loaded again: `script` names it.
    SCRIPT_RELOADED = "script.reloaded";
    /// The actions' file can't be read or doesn't bind: `path` names it.
    ACTIONS_BAD_FILE = "actions.bad_file";
    /// A run's frame times, ticks, memory, GPU and build, as it ends without an engine error.
    ENGINE_PERF = "engine.perf";
    /// What the machine was doing as a run started or ended: CPU, other processes, power, heat.
    ENGINE_SYSTEM = "engine.system";
}
