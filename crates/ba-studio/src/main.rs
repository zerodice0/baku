use ba_studio::{backend::Connector,client::Socket};
use ba_supervisor::{DEFAULT_SESSION,SessionManager};
use std::path::PathBuf;

fn main()->eframe::Result {
    let session=std::env::var("BAKU_SESSION").ok().filter(|name|!name.is_empty()).unwrap_or_else(||DEFAULT_SESSION.to_owned());
    let name=session.clone();
    let connector:Connector=Box::new(move|| {
        if let Some(path)=std::env::var_os("BAKU_SOCKET").filter(|path|!path.is_empty()) {
            let token=std::env::var("BAKU_TOKEN").ok().filter(|v|!v.is_empty());
            return Ok(Socket{path:PathBuf::from(path),token,session:name.clone()});
        }
        let manager=SessionManager::with_default();
        let client=manager.ensure_running(&name).map_err(|e|e.to_string())?;
        Ok(Socket{path:client.socket_path().to_owned(),token:Some(client.token().to_owned()),session:name.clone()})
    });
    let root=std::env::current_dir().unwrap_or_else(|_|PathBuf::from("."));
    ba_studio::launch(&session,connector,None,root,None)
}
