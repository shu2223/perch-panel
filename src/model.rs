#[derive(Clone, Default)]
pub struct Snapshot {
    pub version: String,
    pub services: Vec<Service>,
    pub images: Vec<Resource>,
    pub volumes: Vec<Resource>,
    pub networks: Vec<Resource>,
}

#[derive(Clone, Default)]
pub struct Service {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub ports: Vec<String>,
    pub mounts: Vec<String>,
    pub networks: Vec<String>,
    pub project: Option<String>,
}

#[derive(Clone, Default)]
pub struct Resource {
    pub name: String,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub name: String,
    pub image: &'static str,
    pub port: u16,
    pub internal: u16,
    pub data_path: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
}
