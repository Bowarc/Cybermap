use warp::Filter;

#[macro_use]
extern crate log;

mod api_server;
mod cache;
mod chunk_proxy;
mod osm_proxy;
mod rejection;
mod vec2d;

const ADDR: std::net::SocketAddr = std::net::SocketAddr::V4(std::net::SocketAddrV4::new(
    std::net::Ipv4Addr::new(127, 0, 0, 1),
    0xa44d,
));

#[tokio::main]
async fn main() {
    logger::init([
        logger::Config::default()
            .output(logger::Output::Stdout)
            .filter("warp", log::LevelFilter::Debug)
            .filter("hyper_util", log::LevelFilter::Warn)
            .filter("reqwest", log::LevelFilter::Warn)
            .colored(true),
        logger::Config::default()
            .output(logger::Output::new_timed_file(
                "./logs/server.log",
                std::time::Duration::from_hours(1),
            ))
            .filter("warp", log::LevelFilter::Debug)
            .filter("hyper_util", log::LevelFilter::Warn)
            .filter("reqwest", log::LevelFilter::Warn)
            .colored(true),
    ]);

    trace!(
        "\n╭{line}╮\n│{message:^30}│\n╰{line}╯",
        line = "─".repeat(30),
        message = "Server start"
    );

    let proxy_route = osm_proxy::build_route();

    let chunk_proxy_route = chunk_proxy::build_route();

    let file_server = {
        let static_dir = warp::fs::dir("static");

        warp::get()
            .and(static_dir.clone())
            .or(warp::path::path("map")
                .and(warp::path::end())
                .and(static_dir))
            .recover(rejection::not_found)
    };

    debug!("Listening on http://{}:{}", ADDR.ip(), ADDR.port());

    warp::serve(
        proxy_route
            .or(chunk_proxy_route)
            .or(file_server)
            .recover(rejection::unknown),
    )
    .run(ADDR)
    .await;
}
