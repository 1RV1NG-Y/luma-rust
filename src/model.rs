use std::path::PathBuf;

pub const PAGE_SIZE: usize = 120;

#[derive(Clone, Debug)]
pub struct Photo {
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub modified_ns: i64,
    pub favorite: bool,
    pub missing: bool,
    pub rating: u8,
}

#[derive(Clone, Debug)]
pub struct Collection {
    pub id: String,
    pub name: String,
    pub path: Option<PathBuf>,
    pub count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    All,
    Favorites,
    Library(String),
    Album(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Newest,
    Name,
    Oldest,
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub scope: Scope,
    pub search: String,
    pub sort: Sort,
}

#[derive(Clone, Debug, Default)]
pub struct Overview {
    pub total: usize,
    pub favorites: usize,
    pub libraries: Vec<Collection>,
    pub albums: Vec<Collection>,
}
