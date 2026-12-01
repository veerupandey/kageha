#![cfg(target_os = "linux")]

use kageha_computer::client::ComputerClient;
use serde_json::{json, Value};
use std::{
    fs::DirBuilder,
    os::unix::fs::DirBuilderExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{xproto::*, Event},
    wrapper::ConnectionExt as _,
    COPY_FROM_PARENT, CURRENT_TIME, NONE,
};

#[test]
#[ignore = "requires an isolated X11 display with Openbox and xdotool"]
fn same_app_windows_keep_focus_and_pointer_independent() {
    assert_eq!(
        std::env::var("KAGEHA_COMPUTER_NATIVE_X11").as_deref(),
        Ok("1"),
        "set KAGEHA_COMPUTER_NATIVE_X11=1 to exercise the native X11 backend"
    );
    let (conn, screen) = x11rb::connect(None).unwrap();
    let screen = &conn.setup().roots[screen];
    let root = screen.root;
    let pid = std::process::id();
    let atom = |name| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let clients = atom(b"_NET_CLIENT_LIST");
    let pid_atom = atom(b"_NET_WM_PID");
    let create_window = |title: &[u8], x, color| {
        let id = conn.generate_id().unwrap();
        conn.create_window(
            COPY_FROM_PARENT as u8,
            id,
            root,
            x,
            60,
            260,
            180,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new().background_pixel(color).event_mask(
                EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION
                    | EventMask::KEY_PRESS,
            ),
        )
        .unwrap()
        .check()
        .unwrap();
        conn.change_property32(PropMode::REPLACE, id, pid_atom, AtomEnum::CARDINAL, &[pid])
            .unwrap()
            .check()
            .unwrap();
        conn.change_property8(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"two-windows\0KagehaFixture\0",
        )
        .unwrap()
        .check()
        .unwrap();
        conn.change_property8(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            title,
        )
        .unwrap()
        .check()
        .unwrap();
        conn.map_window(id).unwrap().check().unwrap();
        id
    };
    let target = create_window(b"Kageha target", 60, 0x2255bb);
    let user = create_window(b"Operator sibling", 160, 0xbb5522);
    let timeout = Instant::now() + Duration::from_secs(4);
    loop {
        let list = conn
            .get_property(false, root, clients, AtomEnum::WINDOW, 0, 32)
            .unwrap()
            .reply()
            .unwrap();
        if let Some(entries) = list.value32() {
            let entries: Vec<_> = entries.collect();
            if entries.contains(&target) && entries.contains(&user) {
                break;
            }
        }
        assert!(
            Instant::now() < timeout,
            "window manager did not map both fixture windows"
        );
        thread::sleep(Duration::from_millis(25));
    }
    for (id, x) in [(target, "60"), (user, "160")] {
        let id = id.to_string();
        assert!(Command::new("xdotool")
            .args(["windowmove", "--sync", &id, x, "60"])
            .status()
            .unwrap()
            .success());
    }
    let origin = |id| {
        conn.translate_coordinates(id, root, 0, 0)
            .unwrap()
            .reply()
            .unwrap()
    };
    let target_origin = origin(target);
    let sibling_origin = origin(user);
    assert!(
        (sibling_origin.dst_x..sibling_origin.dst_x + 260).contains(&(target_origin.dst_x + 220))
    );
    assert!(
        (sibling_origin.dst_y..sibling_origin.dst_y + 180).contains(&(target_origin.dst_y + 120))
    );
    let focus = |window| {
        conn.set_input_focus(InputFocus::PARENT, window, CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap()
    };
    focus(user);
    conn.warp_pointer(NONE, user, 0, 0, 0, 0, 70, 70)
        .unwrap()
        .check()
        .unwrap();
    let before = conn.query_pointer(root).unwrap().reply().unwrap();
    while conn.poll_for_event().unwrap().is_some() {}

    let dir = std::env::temp_dir().join(format!("kageha-x11-fixture-{pid}"));
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let mut client = ComputerClient::launch_with_input(
        Path::new(env!("CARGO_BIN_EXE_kageha-computer")),
        &dir.join("actions.sqlite"),
        "fixture",
        "owned-display",
    )
    .unwrap();
    assert_eq!(client.info()["background_window_pointer"], true);
    assert_eq!(client.info()["background_accessibility"], false);
    let mut request = 0;
    let mut call = |method: &str, args: Value| {
        request += 1;
        client
            .call(method, args, &format!("case-{request}"))
            .unwrap()
    };
    let windows = call("list_windows", json!({"pid":pid}));
    assert!(windows["result"]["windows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["window_id"] == target));
    assert!(windows["result"]["windows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["window_id"] == user));
    let wrong_pid = call(
        "inspect",
        json!({"pid":pid+1,"window_id":target,"include_screenshot":true}),
    );
    assert_ne!(wrong_pid["status"], "ok", "{wrong_pid}");
    let redaction = call(
        "inspect",
        json!({"pid":pid,"window_id":target,"include_screenshot":true,"blocked_urls":["example.invalid"]}),
    );
    assert_ne!(redaction["status"], "ok", "{redaction}");

    let lease = call("acquire", json!({"mode":"background","ttl_ms":30000}));
    assert_eq!(lease["status"], "ok", "{lease}");
    let observe = || json!({"lease_id":lease["lease_id"],"pid":pid,"window_id":target,"include_screenshot":true,"image_format":"png"});
    let action = |observation: &Value| {
        json!({"lease_id":lease["lease_id"],"observation_id":observation["observation_id"],
        "action":{"method":"click","args":{"x":92,"y":86}}})
    };

    let mut typing = Command::new("xdotool")
        .args(["key", "--repeat", "24", "--delay", "20", "a"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(55));
    let observed = call("observe", observe());
    assert_eq!(observed["status"], "ok", "{observed}");
    let capture = image::open(observed["result"]["screenshot_file_path"].as_str().unwrap())
        .unwrap()
        .to_rgb8();
    assert_eq!(capture.dimensions(), (260, 180));
    assert_eq!(
        capture.get_pixel(220, 120).0,
        [0x22, 0x55, 0xbb],
        "sibling pixels must not enter exact-window capture"
    );

    let outcome = call("execute", action(&observed));
    assert_eq!(outcome["status"], "ok", "{outcome}");
    assert_eq!(outcome["execution_phase"], "dispatch_acknowledged");
    assert_ne!(outcome["background_target_in_use"], true);
    assert!(typing.wait().unwrap().success());
    assert_eq!(conn.get_input_focus().unwrap().reply().unwrap().focus, user);
    let after = conn.query_pointer(root).unwrap().reply().unwrap();
    assert_eq!((before.root_x, before.root_y), (after.root_x, after.root_y));
    let mut user_typed = false;
    let mut target_clicked = false;
    while let Some(event) = conn.poll_for_event().unwrap() {
        match event {
            Event::KeyPress(event) if event.event == user => user_typed = true,
            Event::ButtonRelease(event)
                if event.event == target && (event.event_x, event.event_y) == (92, 86) =>
            {
                target_clicked = true
            }
            Event::ButtonPress(event) if event.event == user => {
                panic!("agent clicked the operator's window")
            }
            _ => {}
        }
    }
    assert!(
        user_typed,
        "operator keyboard events did not reach the focused sibling"
    );
    assert!(
        target_clicked,
        "agent action was not delivered to the unfocused target"
    );

    let observed = call("observe", observe());
    assert_eq!(observed["status"], "ok", "{observed}");
    focus(target);
    let blocked = call("execute", action(&observed));
    assert_eq!(
        blocked["error"]["code"], "background_target_in_use",
        "{blocked}"
    );
    focus(user);
    let recovered = call("observe", observe());
    assert_eq!(recovered["status"], "ok", "{recovered}");
    let batch = call(
        "execute_batch",
        json!({"lease_id":lease["lease_id"],"observation_id":recovered["observation_id"],"steps":[
            {"method":"move","args":{"x":45,"y":55}},
            {"method":"drag","args":{"path":[{"x":45,"y":55},{"x":63,"y":81},{"x":101,"y":101}]}}
        ]}),
    );
    assert_eq!(batch["status"], "ok", "{batch}");
    let mut dragged = false;
    while let Some(event) = conn.poll_for_event().unwrap() {
        if let Event::MotionNotify(event) = event {
            dragged |= event.event == target
                && event.state == KeyButMask::BUTTON1
                && (event.event_x, event.event_y) == (101, 101);
        }
    }
    assert!(
        dragged,
        "agent drag motion did not reach the original unfocused window"
    );
    assert_eq!(conn.get_input_focus().unwrap().reply().unwrap().focus, user);
    let after = conn.query_pointer(root).unwrap().reply().unwrap();
    assert_eq!((before.root_x, before.root_y), (after.root_x, after.root_y));
    println!("One PID and two overlapping windows. Operator keys reached the sibling, agent click and drag dispatched to the target, and focus and cursor stayed with the operator. Focusing the target blocked input and returning to the sibling restored it.");
}
