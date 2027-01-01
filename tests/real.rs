//! Checks against real data and a real TorrServe. They need files or the network, so they run
//! only on request:
//!
//! ```sh
//! HOMELIB_TEST_INPX=path.inpx cargo test --release --test real catalog -- --ignored --nocapture
//! cargo test --test real update -- --ignored --nocapture
//! HOMELIB_HOME=empty-dir HOMELIB_TEST_MAGNET=magnet:?... cargo test --test real torrent -- --ignored --nocapture
//! ```

use std::time::Instant;

use homelib::core::{
    books,
    config::{Config, Library, ServerMode},
    filter::Columns,
    library,
    progress::Job,
    search::{Query, SortKey, search},
    server::Server,
    update,
};

fn timed<T>(name: &str, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let value = work();
    println!("{name}: {:?}", start.elapsed());
    value
}

#[test]
#[ignore = "needs HOMELIB_TEST_INPX"]
fn catalog() {
    // Several files, separated like folders in PATH, make one catalogue.
    let files = std::env::var_os("HOMELIB_TEST_INPX").unwrap();
    let library =
        |path: std::path::PathBuf| Library { inpx_path: path.display().to_string(), ..Default::default() };
    let config =
        Config { libraries: std::env::split_paths(&files).map(library).collect(), ..Default::default() };
    let catalog = timed("open", || library::open_local(&config, &Job::default())).unwrap().catalog.unwrap();
    println!("{} books, {:?}", catalog.len(), catalog.sources);
    assert!(catalog.len() > 1000);

    for text in [
        "",
        "а",
        "чук и гек",
        "стругацкие",
        "мед",
        "толстой война",
        "булгоков мастер",
        "дастоевский",
        "гари потер",
    ] {
        let query = Query { text: text.into(), ..Default::default() };
        let found = timed(&format!("search {text:?}"), || search(&catalog, &query));
        println!(
            "  {} books, {} similar, years {:?}, top genre {:?}",
            found.books.len(),
            found.similar,
            found.years,
            found.genres.first()
        );
        for id in found.books.iter().take(3) {
            let book = catalog.book(*id);
            println!("    {} | {} | {}", book.title(), book.authors(), book.series_label());
        }
    }
    for (name, columns) in [
        ("authors", Columns { authors: "стругацкие".into(), ..Default::default() }),
        ("genres", Columns { genres: "фант".into(), ..Default::default() }),
        ("date", Columns { date: "2020-2022".into(), ..Default::default() }),
    ] {
        let query = Query { columns, ..Default::default() };
        let found = timed(&format!("column {name}"), || search(&catalog, &query));
        println!("  {} books, {} similar", found.books.len(), found.similar);
        for id in found.books.iter().take(3) {
            let book = catalog.book(*id);
            println!("    {} | {}", book.title(), book.authors());
        }
    }
    for sort in [SortKey::Title, SortKey::Series, SortKey::Date] {
        timed(&format!("sort {sort:?}"), || search(&catalog, &Query { sort, ..Default::default() }));
    }
}

#[test]
#[ignore = "needs the network"]
fn update() {
    let latest = timed("check", || update::check("0.0.0")).unwrap().expect("there are releases");
    println!("latest is {latest}");
    assert_eq!(update::check(&latest).unwrap(), None);
}

#[test]
#[ignore = "needs HOMELIB_TEST_MAGNET, HOMELIB_HOME and the network"]
fn torrent() {
    assert!(std::env::var_os("HOMELIB_HOME").is_some(), "keep real data out of the test");
    let folder = tempfile::tempdir().unwrap();
    // A server that is already running; without it the managed one is used.
    let existing = std::env::var("HOMELIB_TEST_SERVER").ok();
    let library = Library { magnet: std::env::var("HOMELIB_TEST_MAGNET").unwrap(), ..Default::default() };
    let config = Config {
        server_mode: if existing.is_some() { ServerMode::Existing } else { ServerMode::Managed },
        server_url: existing.clone().unwrap_or_default(),
        libraries: vec![library.clone()],
        download_dir: folder.path().into(),
        ..Default::default()
    };
    let job = Job::default();
    let server = timed("server", || Server::connect(&config, &job)).unwrap();
    println!("{} at {}", server.version, server.client.url());
    timed("fetch", || library::fetch(&library, &server.client, server.is_managed(), None, &job)).unwrap();
    let catalog = library::open_local(&config, &job).unwrap().catalog.unwrap();
    println!("{} books, {:?}", catalog.len(), catalog.sources);

    let found = search(&catalog, &Query { text: "чук и гек гайдар".into(), ..Default::default() });
    let request = books::Request::new(&catalog.book(found.books[0]));
    let path = timed("book", || books::download(folder.path(), &server, &request, &job)).unwrap();
    let size = std::fs::metadata(&path).unwrap().len();
    println!("{} ({size} bytes)", path.display());
    assert_eq!(size, catalog.book(found.books[0]).size());

    let client = server.client.clone();
    timed("stop", || drop(server));
    assert_eq!(client.echo().is_err(), existing.is_none(), "only the managed server is stopped");
}
