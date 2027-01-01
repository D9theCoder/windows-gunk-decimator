//! What can be cleaned inside a distro. Every entry names exact folders. `~/.cache` as a whole is not
//! one of them: Poetry keeps live environments in it, JetBrains IDEs keep their Local History there,
//! and Hugging Face keeps the login token next to the models.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Deletes what is inside the folders, or only the files that `filter` of the entry matches.
    Delete,
    /// Runs the cleanup command of the tool itself. It gets the folders as arguments.
    Command(&'static str),
    /// The system journal, which keeps its newest part.
    Journal,
}

pub struct Cache {
    pub id: &'static str,
    pub name: &'static str,
    pub tier: u8,
    /// Below the home folder, or absolute. `{uid}` is the number of the user.
    pub folders: &'static [&'static str],
    /// Tests of `find` that a file must pass. Empty means everything.
    pub filter: &'static str,
    pub method: Method,
    /// Belongs to the system, so only root can change it.
    pub root: bool,
    /// The entry is for a system that has one of these commands. Empty means every system.
    pub needs: &'static [&'static str],
    /// The cleanup waits while one of these runs.
    pub programs: &'static [&'static str],
    pub summary: &'static str,
}

impl Cache {
    const fn files(mut self, filter: &'static str) -> Self {
        self.filter = filter;
        self
    }

    const fn command(mut self, command: &'static str) -> Self {
        self.method = Method::Command(command);
        self
    }

    const fn system(mut self) -> Self {
        self.root = true;
        self
    }

    const fn needs(mut self, commands: &'static [&'static str]) -> Self {
        self.needs = commands;
        self
    }

    const fn busy(mut self, programs: &'static [&'static str]) -> Self {
        self.programs = programs;
        self
    }
}

const fn safe(
    id: &'static str,
    name: &'static str,
    folders: &'static [&'static str],
    summary: &'static str,
) -> Cache {
    Cache {
        id,
        name,
        tier: 1,
        folders,
        filter: "",
        method: Method::Delete,
        root: false,
        needs: &[],
        programs: &[],
        summary,
    }
}

const fn review(
    id: &'static str,
    name: &'static str,
    folders: &'static [&'static str],
    summary: &'static str,
) -> Cache {
    let mut cache = safe(id, name, folders, summary);
    cache.tier = 2;
    cache
}

const AGAIN: &str = "Downloaded packages. They are downloaded again.";
const BUILT: &str = "Build results. They are made again, so the next build is slower.";
const TEMPORARY: &str = "Temporary files and logs older than one day. Your chats stay.";
const OLDER_THAN_A_DAY: &str = "-mmin +1440";

pub const CACHES: &[Cache] = &[
    // Package managers of languages.
    safe(
        "npm",
        "npm Cache",
        &[
            ".npm/_cacache",
            ".npm/_npx",
            ".npm/_prebuilds",
            ".npm/_logs",
        ],
        AGAIN,
    ),
    safe(
        "yarn",
        "Yarn Cache",
        &[".cache/yarn", ".yarn/berry/cache"],
        AGAIN,
    ),
    safe("bun", "Bun Package Cache", &[".bun/install/cache"], AGAIN).busy(&["bun"]),
    safe(
        "deno",
        "Deno Cache",
        &[
            ".cache/deno/remote",
            ".cache/deno/npm",
            ".cache/deno/gen",
            ".cache/deno/deps",
        ],
        AGAIN,
    )
    .busy(&["deno"]),
    safe(
        "node-tools",
        "Node Build Downloads",
        &[
            ".cache/node-gyp",
            ".cache/electron",
            ".cache/electron-builder",
            ".cache/typescript",
            ".nvm/.cache",
        ],
        "Downloaded build files. They come back when needed.",
    ),
    safe("uv", "Python uv Cache", &[".cache/uv"], AGAIN).busy(&["uv"]),
    safe("pip", "Python pip Cache", &[".cache/pip"], AGAIN).busy(&["pip", "pip3"]),
    safe(
        "poetry",
        "Python Poetry Cache",
        &[".cache/pypoetry/cache", ".cache/pypoetry/artifacts"],
        "Downloaded packages. Your environments stay.",
    )
    .busy(&["poetry"]),
    safe("pipenv", "Pipenv Cache", &[".cache/pipenv"], AGAIN),
    safe(
        "pre-commit",
        "pre-commit Hooks",
        &[".cache/pre-commit"],
        "Downloaded hooks. The next commit installs them again.",
    )
    .busy(&["pre-commit"]),
    safe(
        "cargo",
        "Cargo Registry & Git Cache",
        &[
            ".cargo/registry/cache",
            ".cargo/registry/src",
            ".cargo/git/checkouts",
            ".cargo/git/db",
        ],
        AGAIN,
    )
    .busy(&["cargo", "rustc"]),
    safe(
        "rustup",
        "Rustup Downloads",
        &[".rustup/downloads", ".rustup/tmp"],
        "Installer files. Your toolchains stay.",
    )
    .busy(&["rustup"]),
    safe(
        "gradle",
        "Gradle Cache",
        &[".gradle/caches", ".gradle/wrapper/dists"],
        AGAIN,
    )
    .busy(&["java"]),
    safe(
        "nuget",
        "NuGet Package Cache",
        &[
            ".nuget/packages",
            ".local/share/NuGet/v3-cache",
            ".local/share/NuGet/http-cache",
        ],
        AGAIN,
    )
    .busy(&["dotnet"]),
    safe(
        "composer",
        "PHP Composer Cache",
        &[".cache/composer", ".composer/cache"],
        AGAIN,
    ),
    safe("bundler", "Ruby Bundler Cache", &[".bundle/cache"], AGAIN),
    // Compilers.
    safe("go-build", "Go Build Cache", &[".cache/go-build"], BUILT).busy(&["go"]),
    safe(
        "ccache",
        "C and C++ Compiler Cache",
        &[".ccache", ".cache/ccache", ".cache/sccache"],
        BUILT,
    ),
    safe("zig", "Zig Cache", &[".cache/zig"], BUILT).busy(&["zig"]),
    safe(
        "vcpkg",
        "vcpkg Build Cache",
        &[".cache/vcpkg/archives"],
        BUILT,
    ),
    // Desktop, editors, and tools.
    safe(
        "thumbnails",
        "Thumbnails",
        &[".cache/thumbnails"],
        "Small previews of pictures. They are made again.",
    ),
    safe(
        "android",
        "Android Tool Cache",
        &[".android/cache"],
        "Downloaded lists of the Android tools.",
    ),
    safe(
        "editor-logs",
        "VS Code Server Logs & Downloads",
        &[
            ".vscode-server/data/logs",
            ".vscode-server/data/CachedExtensionVSIXs",
            ".cursor-server/data/logs",
            ".cursor-server/data/CachedExtensionVSIXs",
        ],
        "Logs and installer files of the editor. Your extensions stay.",
    )
    .files(OLDER_THAN_A_DAY),
    safe(
        "t3code",
        "T3 Code Cache & Logs",
        &[".cache/t3code", ".t3/userdata/logs"],
        "Temporary files and logs. Your chats stay.",
    ),
    safe(
        "ai-logs",
        "AI Coding Agent Logs",
        &[
            ".claude/debug",
            ".claude/logs",
            ".claude/statsig",
            ".codex/log",
            ".gemini/tmp/error-reports",
            ".copilot/logs",
            ".opencode/cache",
            ".local/share/opencode/log",
        ],
        TEMPORARY,
    )
    .files(OLDER_THAN_A_DAY),
    safe(
        "droid-logs",
        "Factory Droid Old Logs",
        &[".factory/logs"],
        "Old logs with a date in the name. The current log stays.",
    )
    .files("-name '*.log.20*' -mtime +7"),
    safe(
        "ai-temp",
        "AI Agent Temporary Files",
        &["/tmp/claude-{uid}", "/tmp/node-compile-cache"],
        TEMPORARY,
    )
    .files(OLDER_THAN_A_DAY),
    safe(
        "old-programs",
        "Old Program Copies",
        &[".local/bin"],
        "Old copies that an update left. The programs in use stay.",
    )
    .files("-maxdepth 1 -name '*.[0-9][0-9][0-9][0-9][0-9][0-9]*.old'"),
    // The system.
    safe(
        "apt",
        "Downloaded System Packages (apt)",
        &["/var/cache/apt/archives"],
        "Installer files of packages that are already installed.",
    )
    .files("-name '*.deb'")
    .command("apt-get clean")
    .busy(&["apt", "apt-get", "dpkg"])
    .needs(&["apt-get"])
    .system(),
    safe(
        "dnf",
        "Downloaded System Packages (dnf)",
        &["/var/cache/dnf", "/var/cache/libdnf5", "/var/cache/yum"],
        "Installer files and package lists. They are downloaded again.",
    )
    .files("-name '*.rpm'")
    .command("if command -v dnf >/dev/null; then dnf clean all; else yum clean all; fi")
    .busy(&["dnf", "yum", "rpm"])
    .needs(&["dnf", "yum"])
    .system(),
    safe(
        "zypper",
        "Downloaded System Packages (zypper)",
        &["/var/cache/zypp/packages"],
        "Installer files of packages that are already installed.",
    )
    .command("zypper --non-interactive clean")
    .busy(&["zypper", "rpm"])
    .needs(&["zypper"])
    .system(),
    safe(
        "apk",
        "Downloaded System Packages (apk)",
        &["/var/cache/apk"],
        "Installer files of packages that are already installed.",
    )
    .files("-name '*.apk'")
    .busy(&["apk"])
    .needs(&["apk"])
    .system(),
    Cache {
        method: Method::Journal,
        ..safe(
            "journal",
            "Old System Logs",
            &["/var/log/journal"],
            "Old logs of Linux. The newest 50 MB stay.",
        )
        .system()
    },
    // To review.
    review(
        "pacman",
        "Downloaded System Packages (pacman)",
        &["/var/cache/pacman/pkg"],
        "Installer files. After this, you cannot go back to an older version from them.",
    )
    .files("-name '*.pkg.tar*'")
    .busy(&["pacman"])
    .needs(&["pacman"])
    .system(),
    review(
        "apt-lists",
        "apt Package Lists",
        &["/var/lib/apt/lists"],
        "Run \"apt update\" before you install a package again.",
    )
    .files("-maxdepth 1 -name '*_*'")
    .busy(&["apt", "apt-get", "dpkg"])
    .needs(&["apt-get"])
    .system(),
    review(
        "rotated-logs",
        "Rotated System Logs",
        &["/var/log"],
        "Old log files. Keep them if you must look into a problem of the past.",
    )
    .files("\\( -name '*.gz' -o -name '*.[0-9]' -o -name '*.old' \\)")
    .system(),
    review(
        "crashes",
        "Crash Dumps",
        &["/var/crash", "/var/lib/systemd/coredump"],
        "Memory of programs that crashed. Keep them if you debug one.",
    )
    .system(),
    review(
        "go-modules",
        "Go Module Cache",
        &["go/pkg/mod"],
        "Downloaded packages. The next build needs internet.",
    )
    .busy(&["go"]),
    review(
        "pnpm",
        "pnpm Package Store",
        &[".local/share/pnpm/store"],
        "Downloaded packages. The next install needs internet.",
    )
    .busy(&["pnpm"]),
    review(
        "maven",
        "Maven Local Repository",
        &[".m2/repository"],
        "Java packages. Your own local builds in it are lost.",
    )
    .busy(&["java", "mvn"]),
    review(
        "dart",
        "Dart and Flutter Packages",
        &[".pub-cache/hosted", ".pub-cache/git"],
        "Downloaded packages. Tools that you installed with pub stop until you get them again.",
    ),
    review(
        "bazel",
        "Bazel Cache",
        &[".cache/bazel"],
        "Build results of all projects. The next build takes long.",
    )
    .busy(&["bazel"]),
    review(
        "conda",
        "Conda Package Cache",
        &[
            "miniconda3/pkgs",
            "anaconda3/pkgs",
            "miniforge3/pkgs",
            "mambaforge/pkgs",
        ],
        "Downloaded packages, removed by conda itself. Your environments stay.",
    )
    .command("for p in \"$@\"; do \"${p%/pkgs}/bin/conda\" clean --all --yes; done")
    .busy(&["conda", "mamba"]),
    review(
        "huggingface",
        "Hugging Face Models",
        &[".cache/huggingface/hub"],
        "Large AI models. Downloading them again takes long.",
    ),
    review(
        "torch",
        "PyTorch and Whisper Models",
        &[".cache/torch", ".cache/whisper"],
        "Large AI models. Downloading them again takes long.",
    ),
    review(
        "ollama",
        "Ollama Models",
        &[".ollama/models"],
        "Downloaded AI models. To remove only one, run: ollama rm <name>.",
    )
    .busy(&["ollama"]),
    review(
        "playwright",
        "Test Browsers",
        &[".cache/ms-playwright", ".cache/puppeteer", ".cache/Cypress"],
        "Browsers for tests. You must install them again.",
    ),
    review(
        "trash",
        "Linux Trash",
        &[".local/share/Trash"],
        "Files that you deleted in Linux. You cannot get them back.",
    ),
];

/// Folders that hold one entry for each installed version of a tool. The newest, the highest version,
/// and everything that a running program or a link uses stay.
pub const VERSION_FOLDERS: &[&str] = &[
    ".local/share/claude/versions",
    ".claude/remote/ccd-cli",
    ".vscode-server/bin",
    ".vscode-server/cli/servers",
    ".cursor-server/bin",
    ".t3/wsl-runtime",
    ".t3/tools/cloudflared",
    ".codex/packages/app-server-daemon/releases",
    ".factory/bin/versions",
];
