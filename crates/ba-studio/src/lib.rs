//! Desktop editor for a Baku session.
mod app;
pub mod backend;
mod keymap;
pub(crate) mod layout_data;
mod native_input;
mod redraw_trace;
mod revisions;
mod studio_data;
mod theme;

use std::{io::{Read,Write},path::PathBuf};

pub fn launch(
    session:&str,
    connect:backend::Connector,
    extensions:Option<PathBuf>,
    root:PathBuf,
    script:Option<PathBuf>,
)->eframe::Result {
    let completion=script.as_ref().map(|_|app::driver::Completion::default());
    let driver=match script.zip(completion.as_ref()){
        Some((path,completion))=>Some(app::driver::Driver::read(&path,completion.clone())
            .map_err(|error|eframe::Error::AppCreation(Box::new(error)))?),
        None=>None,
    };
    let name=session.to_owned();
    let daemon=backend::Daemon::new(connect,extensions,root.clone());
    let input=native_input::NativeInput::default();
    let app_input=input.clone();
    let event_loop=winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event().build()?;
    let inner=eframe::create_native(
        &format!("Baku Studio — {session}"),
        eframe::NativeOptions {
            viewport:egui::ViewportBuilder::default().with_inner_size([1440.,900.]).with_min_inner_size([560.,360.]).with_drag_and_drop(true),
            renderer:eframe::Renderer::Wgpu,
            ..Default::default()
        },
        Box::new(move|cc|Ok(Box::new(app::Studio::new(cc,name,root,daemon,app_input,driver)))),
        &event_loop,
    );
    event_loop.run_app(&mut native_input::EventLoop{inner,input})?;
    if let Some(completion)=completion {
        completion.lock().unwrap_or_else(|error|error.into_inner()).take()
            .unwrap_or_else(||Err("Studio was closed before the script finished".into()))
            .map_err(|error|eframe::Error::AppCreation(Box::new(std::io::Error::other(error))))?;
    }
    Ok(())
}

fn workspace_template()->std::io::Result<PathBuf> {
    let factory=ba_core::dom::NativeEngine::factory_startup_bytes();
    let directory=ba_protocol::platform::config_dir().join("studio");
    let path=directory.join("blender-5.3-workspaces.blend");
    if let Ok(mut file)=std::fs::File::open(&path)
        && file.metadata().is_ok_and(|meta|meta.len()==factory.len() as u64){
        let mut buffer=[0u8;8192];
        if factory.chunks(buffer.len()).all(|expected|{
            let buffer=&mut buffer[..expected.len()];
            file.read_exact(buffer).is_ok()&&buffer==expected
        }){return Ok(path);}
    }
    std::fs::create_dir_all(&directory)?;
    let mut temp=tempfile::NamedTempFile::new_in(directory)?;
    temp.write_all(factory)?;
    temp.as_file().sync_all()?;
    temp.persist(&path).map_err(|err|err.error)?;
    Ok(path)
}


mod canvas;
pub mod client;
pub mod editor;
pub mod editors;
mod fields;
mod python_draw;
pub(crate) mod timeline;
pub mod view3d;
