//! Regression tests for data-loss and safety bugs. Every test works in its own temporary folder.

use std::path::Path;

use windows_gunk_decimator::core::blocklist::HardBlocklist;
use windows_gunk_decimator::core::context::UserContext;

#[test]
fn blocklist_covers_more_user_and_system_data() {
    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\Synthetic"));
    let blocklist = HardBlocklist::from_context(&ctx);
    for path in [
        r"C:\Windows\Fonts",
        r"C:\Windows\Boot\x",
        r"C:\Program Files\Git",
        r"C:\Synthetic\profile\Music",
        r"C:\Synthetic\profile\.ssh",
        r"C:\Synthetic\profile\OneDrive - Work\x",
        r"C:\x\Firefox\Profiles\a",
        r"C:\x\Firefox\Profiles\a\logins.json",
        r"C:\x\Firefox\Profiles\a\cookies.sqlite",
        r"C:\x\disk.vhd",
        r"C:\x\disk.vmdk",
    ] {
        let blocked = blocklist.is_blocked_for_recursive_delete(Path::new(path));
        assert!(blocked.is_some(), "not blocked: {path}");
    }
    for path in [
        r"C:\Windows\Temp\x",
        r"C:\Windows\SoftwareDistribution\Download",
        r"C:\Program Files (x86)\Steam\appcache\httpcache",
        r"C:\x\Firefox\Profiles\a\cache2",
        r"C:\p\node_modules\cookies",
        r"C:\p\.venv\Lib\site-packages\django\contrib\sessions",
    ] {
        let blocked = blocklist.is_blocked_for_recursive_delete(Path::new(path));
        assert_eq!(blocked, None, "{path}");
    }
}
