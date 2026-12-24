use super::*;

fn hello(window_id: WindowId) -> ClientMessage {
    ClientMessage::Hello {
        window_id: Some(window_id),
        clipboard_gating: false,
        takeover: false,
        join_window: false,
        terminal_images: TerminalImageCapabilities::default(),
        ci_run_bar: true,
        pi_provider: false,
        agent_api: false,
        workspace_transfer: false,
        workspace_move: false,
        tab_transfer: false,
        ai_background_wait: false,
        lan_approval_dismiss: false,
        binary_output: false,
        program_resume: false,
    }
}

fn server_for_root(window: WindowId, root: &Path) -> IpcServerState {
    let mut wm = WorkspaceManager::new(vec![PathBuf::from("/work")]);
    add_ci_workspace(&mut wm, window, root);
    transfer_server_state(
        Arc::new(RwLock::new(wm)),
        new_live_session_registry(),
        new_window_shares(),
    )
}

async fn next_ci_set(reader: &mut (impl tokio::io::AsyncRead + Unpin), root: &Path) -> CiRunState {
    let ServerMessage::CiRunState { repo_root, delta: CiRunDelta::Set(state) } =
        next_frame(reader, "CI head").await
    else {
        panic!("missing CI state")
    };
    assert_eq!(repo_root, root);
    state
}

// @lat: [[test#GitHub CI Tracking#Replay and workspace moves]]
#[tokio::test]
async fn ci_replay_between_welcome_and_session_list_restores_the_exact_stack() {
    let window = WindowId::new();
    let root = Path::new("/work/scribe");
    let server = server_for_root(window, root);
    let heads = vec![
        CiRunState { rollup: CiRunStatus::Success, ..ci_state("newest") },
        ci_state("pending"),
        CiRunState { rollup: CiRunStatus::Failure, ..ci_state("oldest") },
    ];
    {
        let mut views = server.ci_views.write().await;
        views.shown.insert(root.to_owned(), heads.clone());
        views.shown.insert(PathBuf::from("/work/other"), vec![ci_state("hidden")]);
    }
    for _ in 0..2 {
        let (writer, mut client) = ci_test_writer();
        let attached_ids = Arc::default();
        let conn = ConnState { server: &server, writer: &writer, attached_ids: &attached_ids };
        assert_eq!(
            claim_hello_window(hello(window), conn, &ControllerIdentity::Local, None).await,
            Some(window)
        );
        ci_replay::refresh_window(&server, window).await;
        handle_list_sessions(
            &server.live_sessions,
            &server.workspace_manager,
            &writer,
            window,
            false,
        )
        .await;
        assert!(matches!(next_frame(&mut client, "welcome").await, ServerMessage::Welcome { .. }));
        let mut displayed = Vec::new();
        for expected in heads.iter().rev() {
            let state = next_ci_set(&mut client, root).await;
            assert!(state.replay);
            assert_eq!(state.head_sha, expected.head_sha);
            assert_eq!(state.rollup, expected.rollup);
            scribe_common::protocol::show_ci_head(&mut displayed, state);
        }
        assert_eq!(displayed, heads);
        assert!(
            matches!(
                next_frame(&mut client, "session list").await,
                ServerMessage::SessionList { .. }
            ),
            "a refresh of unchanged roots must not repeat the stack"
        );
        server.window_shares.write().await.remove(&window);
    }
}

#[tokio::test]
async fn ci_root_change_forgets_old_heads_skips_expired_ones_and_disable_clears_the_rest() {
    let window = WindowId::new();
    let root = Path::new("/work/scribe");
    let other = Path::new("/work/other");
    let server = server_for_root(window, root);
    let (writer, mut client) = ci_test_writer();
    let wm = &server.workspace_manager;
    let shares = &server.window_shares;
    let views = &server.ci_views;
    let session_id = wm.read().await.sessions_for_window(window)[0];
    shares.write().await.insert(window, ci_share(&writer, false));
    assert!(!deliver_ci_details(wm, shares, &writer, root, None).await);
    let expired = CiRunState {
        observed_at_epoch_secs: Some(1),
        rollup: CiRunStatus::Failure,
        ..ci_state("expired")
    };
    views.write().await.shown.insert(root.to_owned(), vec![expired, ci_state("old")]);
    views.write().await.shown.insert(other.to_owned(), vec![ci_state("new")]);
    views.write().await.dismissed.insert(other.to_owned(), vec!["dismissed".into()]);
    ci_replay::attach(&server, window, &writer).await;
    assert!(deliver_ci_details(wm, shares, &writer, root, None).await);
    assert!(!deliver_ci_details(wm, shares, &writer, &root.join("child"), None).await);
    send_metadata_event(
        MetadataEvent::CwdChanged(other.join("src")),
        session_id,
        &ClientWriter::default(),
        MetadataRuntime {
            workspace_manager: wm,
            live_sessions: &server.live_sessions,
            window_shares: shares,
            git_ref_watcher: &server.git_ref_watcher,
        },
    )
    .await;
    assert!(!deliver_ci_details(wm, shares, &writer, root, None).await);
    assert!(deliver_ci_details(wm, shares, &writer, other, None).await);
    clear_ci_views(wm, shares, views).await;
    assert!(views.read().await.shown.is_empty());
    assert!(views.read().await.dismissed.is_empty());
    for (repo, sha) in [(root, "old"), (other, "new")] {
        assert_eq!(next_ci_set(&mut client, repo).await.head_sha, sha);
        assert!(matches!(next_frame(&mut client, "cleared").await,
            ServerMessage::CiRunState { repo_root, delta: CiRunDelta::Cleared { head_sha } }
            if repo_root == repo && head_sha == sha));
    }
    shares.write().await.remove(&window);
    assert!(!deliver_ci_details(wm, shares, &writer, other, None).await);
}

// @lat: [[server#Workspaces#Auto-Naming]]
#[tokio::test]
async fn tab_selection_replaces_the_region_project_and_replays_its_ci() {
    let window = WindowId::new();
    let root = Path::new("/work/scribe");
    let other = Path::new("/work/other");
    let mut wm = WorkspaceManager::new(vec![PathBuf::from("/work")]);
    let workspace = add_ci_workspace(&mut wm, window, root);
    let first = wm.sessions_for_window(window)[0];
    let second = SessionId::new();
    wm.add_session(workspace, second, None);
    wm.assign_session_to_window(window, second);
    wm.on_cwd_changed(second, other);
    let server = transfer_server_state(
        Arc::new(RwLock::new(wm)),
        new_live_session_registry(),
        new_window_shares(),
    );
    let (writer, mut client) = ci_test_writer();
    server.window_shares.write().await.insert(window, ci_share(&writer, false));
    server.ci_views.write().await.shown.insert(other.to_owned(), vec![ci_state("new")]);
    ci_replay::attach(&server, window, &writer).await;
    let attached_ids = Arc::default();
    let context = ClientDispatchContext {
        server: &server,
        writer: &writer,
        attached_ids: &attached_ids,
        window_id: window,
        is_remote: false,
    };
    handle_report_workspace_tree(
        WorkspaceTreeNode::Leaf {
            workspace_id: workspace,
            session_ids: vec![first, second],
            pane_trees: vec![],
            active_tab_index: 1,
        },
        &context,
    )
    .await;
    assert!(matches!(next_frame(&mut client, "selected project").await,
        ServerMessage::WorkspaceNamed { workspace_id, name, project_root }
            if workspace_id == workspace && name == "other" && project_root.as_deref() == Some(other)));
    assert_eq!(next_ci_set(&mut client, other).await.head_sha, "new");
    assert!(
        !deliver_ci_details(&server.workspace_manager, &server.window_shares, &writer, root, None)
            .await
    );
}

#[tokio::test]
async fn ci_workspace_move_transfers_visible_heads_and_detail_authority() {
    let mut fixture = move_fixture(2, [None; 4]).await;
    let root = Path::new("/work/scribe");
    {
        let mut wm = fixture.server.workspace_manager.write().await;
        wm.set_roots(vec![PathBuf::from("/work")]);
        wm.on_cwd_changed(fixture.sessions[0], root);
    }
    ci_replay::attach(&fixture.server, fixture.source_window, &fixture.source_writer).await;
    ci_replay::attach(&fixture.server, fixture.target_window, &fixture.target_writer).await;
    publish_ci_run_delta(
        &fixture.server.workspace_manager,
        &fixture.server.window_shares,
        &fixture.server.ci_views,
        root,
        CiRunDelta::Set(ci_state("head")),
    )
    .await;
    assert_eq!(next_ci_set(&mut fixture.source_read, root).await, ci_state("head"));
    let operation = WorkspaceMoveOperation::InsertAtEdge {
        edge: scribe_common::protocol::WorkspaceTreeEdge::Left,
    };
    assert_eq!(fixture.run(100, 2, operation).await.result, WorkspaceMoveResult::Moved);
    let wm = &fixture.server.workspace_manager;
    let shares = &fixture.server.window_shares;
    let jobs = ServerMessage::CiRunDetails {
        repo_root: root.to_owned(),
        details: scribe_common::protocol::CiRunDetails {
            head_sha: "head".into(),
            jobs: Vec::new(),
            unavailable: false,
        },
    };
    assert!(!deliver_ci_details(wm, shares, &fixture.source_writer, root, Some(&jobs)).await);
    assert!(deliver_ci_details(wm, shares, &fixture.target_writer, root, Some(&jobs)).await);
    assert!(matches!(next_frame(&mut fixture.source_read, "lost root").await,
        ServerMessage::CiRunState { delta: CiRunDelta::Cleared { head_sha }, .. } if head_sha == "head"));
    let moved = next_ci_set(&mut fixture.target_read, root).await;
    assert!(moved.replay);
    assert_eq!(moved.head_sha, "head");
    for reader in [&mut fixture.source_read, &mut fixture.target_read] {
        assert!(matches!(read_move_frame(reader).await, ServerMessage::SessionList { .. }));
    }
    assert_no_further_frame(&mut fixture.source_read).await;
    assert!(matches!(next_frame(&mut fixture.target_read, "jobs").await,
        ServerMessage::CiRunDetails { details, .. } if details.head_sha == "head"));
}
