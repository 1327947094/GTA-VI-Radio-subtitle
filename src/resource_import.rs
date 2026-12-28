// Shared desktop import lifecycle. File pickers and refreshes stay native.
fn start_import(paths: Vec<PathBuf>, dest: PathBuf) {
    let (tx, rx) = mpsc::channel();
    let progress = with_ctx(|ctx| ctx.import_progress.clone());
    *progress.lock().unwrap_or_else(|e| e.into_inner()) = "正在检查 ZIP…".into();
    let spawned = std::thread::Builder::new()
        .name("resource-import".into())
        .spawn(move || {
            let result = resources::archive::import(&paths, &dest, |msg| {
                *progress.lock().unwrap_or_else(|e| e.into_inner()) = msg.to_owned();
            });
            let _ = tx.send(result);
        });
    match spawned {
        Ok(_) => {
            with_ctx(|ctx| {
                ctx.resource_import = Some(rx);
                ctx.local_error = None;
                ctx.drop_open = false;
            });
        }
        Err(err) => {
            with_ctx(|ctx| {
                ctx.local_error = Some(format!("无法启动资源导入：{err}"));
            });
        }
    }
}

fn import_result() -> Option<Result<resources::ResourceInfo, String>> {
    with_ctx(|ctx| {
        let received = ctx.resource_import.as_ref().map(|rx| rx.try_recv());
        match received {
            Some(Ok(result)) => {
                ctx.resource_import = None;
                Some(result)
            }
            Some(Err(TryRecvError::Disconnected)) => {
                ctx.resource_import = None;
                Some(Err("资源导入线程意外结束".to_string()))
            }
            Some(Err(TryRecvError::Empty)) | None => None,
        }
    })
}
