//! The window's size reaches the GPU presenter also when it changes while the game starts.

use super::*;
use crate::desktop::{
    dsu::tests::write_wii_fixture,
    parse,
    session::{BootRequest, NativeGuest},
};
use crate::{INTERFACE_VERSION, Profile, RuntimeTable};

/// A game whose window grows while it boots, as a compositor makes a new window full screen.
struct Growing {
    guest: NativeGuest,
    link: Arc<HostLink>,
}

impl Guest for Growing {
    type Machine = <NativeGuest as Guest>::Machine;

    fn boot(
        &self,
        disc: &mut Disc,
        host: Box<dyn crate::Host>,
        request: &BootRequest<'_>,
    ) -> Result<Self::Machine, String> {
        self.link.update(|input| input.size = [1280, 960]);
        // The window's thread takes the new size every 2 ms. Were it later than this, the
        // resize would only be an ordinary one.
        thread::sleep(Duration::from_millis(300));
        self.guest.boot(disc, host, request)
    }
}

#[test]
fn a_window_that_grows_while_the_game_starts_shows_the_first_field_at_its_new_size() {
    // Run with isolated per-user settings and no process-wide environment mutation.
    const TEST_ROOT: &str = "ALCHEMII_TEST_WINDOW_SIZE_ROOT";
    let Some(root) = std::env::var_os(TEST_ROOT).map(std::path::PathBuf::from) else {
        let root =
            std::env::temp_dir().join(format!("alchemii-window-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let name = concat!(
            "desktop::window::size_tests::",
            "a_window_that_grows_while_the_game_starts_shows_the_first_field_at_its_new_size"
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(TEST_ROOT, &root)
            .env("ALCHEMII_TEST_DIRECTORY", &root)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    if let Err(error) = crate::desktop::vulkan::open(None) {
        println!("window size test skipped: {error}");
        return;
    }
    static TABLE: RuntimeTable = RuntimeTable {
        version: INTERFACE_VERSION,
        regions: &[],
    };
    let path = root.join("disc");
    write_wii_fixture(&path);
    let mut disc = Disc::open(&path).unwrap();
    let storage = root.join("storage");
    let mut args = parse(
        ["--renderer", "gpu", "--no-audio", "--storage"]
            .map(std::ffi::OsString::from)
            .into_iter()
            .chain([storage.into_os_string()]),
    )
    .unwrap();
    let (_, display_values) = startup_display(&disc, &mut args, true).unwrap();
    let config = Config {
        core_hz: 1_000_000,
        ..Config::new(Profile::Wii)
    };
    let link = Arc::new(HostLink::new("Window size test"));
    link.update(|input| {
        input.size = [640, 480];
        input.scale = 1.0;
    });
    let guest = Growing {
        guest: NativeGuest(&TABLE),
        link: link.clone(),
    };
    let (shown, outcome) = thread::scope(|scope| {
        let session = scope.spawn(|| {
            run_session(
                &mut disc,
                config,
                &guest,
                HardwareConfig::default(),
                Vec::new(),
                args,
                &display_values,
                Some(link.clone()),
            )
        });
        let started = Instant::now();
        while link.shown().is_none()
            && !session.is_finished()
            && started.elapsed() < Duration::from_secs(60)
        {
            thread::sleep(Duration::from_millis(2));
        }
        let shown = link.shown();
        link.command(HostCommand::Quit);
        (shown, session.join().unwrap())
    });
    outcome.map(drop).unwrap();
    assert_eq!(shown.expect("a field was shown").output, [1280, 960]);
}
