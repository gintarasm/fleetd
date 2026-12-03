fn main() {
    let fds = protox::compile(["proto/fleet.proto", "proto/handoff.proto"], ["proto"])
        .expect("compile proto");
    prost_build::Config::new()
        // `Bytes` lines: the node hands out slices of one buffer, no copies.
        .bytes([
            ".fleet.v1.AttachOk.history_tail",
            ".fleet.v1.HistoryPage.lines",
        ])
        // Large oneof variants are boxed so `Frame` stays small: it is moved and
        // initialised on every decode (see the `frame_decode` benchmark).
        .boxed(".fleet.v1.Request.kind.spawn")
        .boxed(".fleet.v1.Request.kind.open_pane")
        .boxed(".fleet.v1.Request.kind.forget")
        .boxed(".fleet.v1.Request.kind.acquire_lease")
        .boxed(".fleet.v1.Response.kind.lease_granted")
        .boxed(".fleet.v1.Request.kind.send_message")
        .boxed(".fleet.v1.Request.kind.wait")
        .boxed(".fleet.v1.Request.kind.report")
        .boxed(".fleet.v1.Event.kind.reported")
        .boxed(".fleet.v1.Response.kind.spawned")
        .boxed(".fleet.v1.Response.kind.attached")
        .boxed(".fleet.v1.Response.kind.spawned_attached")
        .boxed(".fleet.v1.Response.kind.restarted")
        .boxed(".fleet.v1.Response.kind.messages_sent")
        .boxed(".fleet.v1.Response.kind.inbox")
        .boxed(".fleet.v1.Response.kind.wait_result")
        .boxed(".fleet.v1.Event.kind.spawn_pending")
        .boxed(".fleet.v1.Request.kind.run_action")
        .boxed(".fleet.v1.Response.kind.action_list")
        .boxed(".fleet.v1.Response.kind.action_result")
        .boxed(".fleet.v1.ActionResult.outcome.spawned")
        .boxed(".fleet.v1.HelloOk.binary")
        .boxed(".fleet.v1.HelloOk.restore")
        // Node primitives (ADR 0091).
        .boxed(".fleet.v1.Request.kind.exec")
        .boxed(".fleet.v1.Response.kind.exec_result")
        .boxed(".fleet.v1.Response.kind.file_data")
        // Roles (M4b).
        .boxed(".fleet.v1.Request.kind.show_role")
        .boxed(".fleet.v1.Request.kind.save_role")
        .boxed(".fleet.v1.Request.kind.spawn_role")
        .boxed(".fleet.v1.Response.kind.role_list")
        .boxed(".fleet.v1.Response.kind.role_detail")
        .boxed(".fleet.v1.Response.kind.module_plan")
        .compile_fds(fds)
        .expect("generate prost types");
    println!("cargo:rerun-if-changed=proto/fleet.proto");
    println!("cargo:rerun-if-changed=proto/handoff.proto");
}
