//! One connect file per feature of the view model (`pr_app::viewmodels::main`).

mod app_backup;
mod follow;
mod import;
mod people;
mod photo_book;
mod places;
mod print;
mod proof;
mod second_screen;
mod slideshow;
mod stacks;
mod video;
mod web_gallery;

use pr_app::viewmodels::main::MainViewModel;

use super::registry::SharedServices;

/// Gives every feature what it needs; each one touches only its own state.
pub fn connect_features(view_model: &mut MainViewModel, services: &SharedServices) {
    second_screen::connect(view_model, services);
    stacks::connect(view_model, services);
    slideshow::connect(view_model, services);
    print::connect(view_model, services);
    photo_book::connect(view_model, services);
    web_gallery::connect(view_model, services);
    import::connect(view_model, services);
    follow::connect(view_model, services);
    app_backup::connect(view_model, services);
    proof::connect(view_model, services);
    places::connect(view_model, services);
    people::connect(view_model, services);
    video::connect(view_model, services);
}
