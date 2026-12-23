//! CPUI upstream hello-style example (step 1 baseline window).

use cpui::{App, Options, Ui};

#[derive(Default)]
struct Hello {
    count: u32,
}

impl App for Hello {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        ui.column().w_fill().p(24).gap(14).children(|ui| {
            ui.heading("Hello, CPUI");
            ui.text("CPUI 0.4.3 baseline window for Peekaboo M0.5.")
                .muted();
            if ui
                .button(format_args!("Clicked {}", self.count))
                .primary()
                .clicked()
            {
                self.count += 1;
            }
        });
    }
}

fn main() -> Result<(), cpui::Error> {
    let options = Options::new("CPUI Hello Spike").size(800, 600).centered();
    cpui::run(options, Hello::default())
}
