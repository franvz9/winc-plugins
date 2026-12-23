mod animation;
mod ansi;
mod app;
mod cell;
mod charts;
mod collector;
mod document;
mod embedded;
mod env;
mod html;
mod kernel;
mod lang;
mod link;
mod markup;
mod model;
mod msg;
mod native;
mod nodes;
mod outputs;
mod page;
mod pyjson;
mod server;
mod session;
#[cfg(test)]
mod tests;
mod util;
mod view;
mod widget_view;
mod widgets;

fn main() {
    app::run();
}
