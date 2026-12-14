//! The DW Sampler panel (type 1), card 13 U, with a source-linked IMG panel below the original controls.
//! Ids: tab · 10000 + the control's `#n` number in four digits (SAMPLE `1.8` is 11800).

use crate::panels::build::*;

mod image;
mod skin;
#[cfg(test)]
use crate::params::menu_value;
pub(crate) use image::{held_time, post_image};

/// LFO mode (p29) on `Tmp Sync`: the `Rate` spinner (p30) takes the `Rate` knob's (p28) slot.
const TMP_SYNC: Show = Show::Item(29, 2);

/// The pitch-bend range `k` semitones, stored as k/12 (the `PB Range` knob has no param).
fn semitones(v: f32) -> String {
    ((v * 12.0).round() as i32).clamp(1, 12).to_string()
}

pub fn panel() -> Option<Panel> {
    Some(
        Panel::new(vstack([
            vstack([
                tabs(0, "SAMPLE · FILTER · FLT ENV · FRQ ENV · LFO").h(Size::U(1.25)),
                vstack([
                    hstack([
                        knob(11100, "Pitch").p(3),
                        knob(11200, "Fine Tune").p(4),
                        v_slider(11300, "Attack").p(1),
                        v_slider(11400, "Decay").p(5),
                        v_slider(11500, "Sustain").p(6),
                        v_slider(11600, "Release").p(2),
                        v_slider(11700, "Slide Time").p(7),
                        knob(11800, "PB Range")
                            .default(2.0 / 12.0)
                            .value_fn(semitones),
                    ]),
                    hstack([
                        text_toggle(12100, "Reverse").p(8),
                        text_toggle(12200, "Loop").p(9),
                        text_toggle(12300, "Legato").p(10),
                        text_toggle(12400, "Mono").p(11),
                    ])
                    .h(Size::U(1.0))
                    .mr(2.0)
                    .ml(2.0),
                ])
                .show(Show::Tab(0)),
                hstack([
                    knob(21000, "Cutoff").p(12),
                    knob(22000, "Resonance").p(13),
                    knob(23000, "Kbd Trk").p(14),
                    knob(24000, "Vel Trk").p(15),
                    spinner(25000, "Filter").p(16),
                ])
                .show(Show::Tab(1)),
                hstack([
                    knob(31000, "Cutoff").p(12),
                    v_slider(32000, "Attack").p(17),
                    v_slider(33000, "Decay").p(18),
                    v_slider(34000, "Sustain").p(19),
                    v_slider(35000, "Release").p(20),
                    v_slider(36000, "Amount").p(21),
                ])
                .show(Show::Tab(2)),
                hstack([
                    v_slider(41000, "Attack").p(22),
                    v_slider(42000, "Decay").p(23),
                    v_slider(43000, "Sustain").p(24),
                    v_slider(44000, "Release").p(25),
                    v_slider(45000, "Amount").p(26),
                ])
                .show(Show::Tab(3)),
                hstack([
                    list(51000, "Hertz · One Shot · Tmp Sync", Bar::Right).p(29),
                    knob(52000, "Rate").p(28).show(Show::Not(&TMP_SYNC)),
                    spinner(53000, "Rate")
                        .p(30)
                        .items_per_column(5)
                        .show(TMP_SYNC),
                    spinner(54000, "Shape").p(27),
                    knob(55000, "Attack").p(33),
                    knob(56000, "Amount").p(31),
                    spinner(57000, "Destination").p(32),
                ])
                .show(Show::Tab(4)),
            ])
            .h(Size::U(5.49)),
            hstack([
                display(image::DISPLAY)
                    .p(34)
                    .w(Size::Flex(2.0))
                    .draw(image::spectrum),
                vstack([
                    hstack([
                        text_toggle(60001, "IMG").p(48).w(Size::U(2.10)),
                        text_toggle(60002, "SHORT LOOP").p(49).w(Size::Flex(1.0)),
                    ])
                    .h(Size::U(0.65)),
                    hstack([
                        knob(61010, "smooth").p(38),
                        knob(61020, "C SPEED").p(39),
                        menu_button(61030, "").p(40),
                    ])
                    .h(Size::U(1.05)),
                    hstack([
                        knob(61100, "TIME").p(34),
                        knob(61110, "LEN").p(50),
                        knob(61200, "F SPEED").p(35),
                        knob(61210, "sharp").p(41),
                    ])
                    .h(Size::U(1.15)),
                    hstack([
                        menu_button(62010, "").p(42),
                        knob(62020, "GAIN SCALE").p(43),
                        knob(62200, "MIX").p(37),
                    ])
                    .h(Size::U(1.35)),
                    hstack([
                        vstack([menu_button(63010, "").p(44), menu_button(63020, "").p(45)]),
                        knob(62100, "F SCALE").p(36),
                        hstack([
                            knob(63040, "FORM SHIFT").p(46).w(Size::Flex(2.0)),
                            knob(63050, "mix").p(47),
                        ]),
                    ]),
                ]),
            ]),
        ]))
        .overlay(skin::paint),
    )
}

#[cfg(test)]
const STRIP: Row = row(
    0,
    Widget::Tabs,
    "SAMPLE · FILTER · FLT ENV · FRQ ENV · LFO",
    [0.0, 0.0, 16.96, 1.25],
)
.h(Size::U(1.25));

#[cfg(test)]
const LFO: &str = "Hertz · One Shot · Tmp Sync";

#[cfg(test)]
const IMAGE_ROWS: [Row; 18] = [
    row(60000, Widget::Display, "", [0.0, 5.49, 11.30, 5.50])
        .p(34)
        .w(Size::Flex(2.0)),
    row(60001, Widget::TextToggle, "IMG", [11.30, 5.49, 2.10, 0.65])
        .p(48)
        .w(Size::U(2.10)),
    row(
        60002,
        Widget::TextToggle,
        "SHORT LOOP",
        [13.40, 5.49, 3.56, 0.65],
    )
    .p(49),
    row(61010, Widget::Knob, "smooth", [11.30, 6.14, 1.89, 1.05]).p(38),
    row(61020, Widget::Knob, "C SPEED", [13.19, 6.14, 1.88, 1.05]).p(39),
    row(61030, Widget::MenuButton, "", [15.07, 6.14, 1.89, 1.05]).p(40),
    row(61100, Widget::Knob, "TIME", [11.30, 7.19, 1.42, 1.15]).p(34),
    row(61110, Widget::Knob, "LEN", [12.72, 7.19, 1.41, 1.15]).p(50),
    row(61200, Widget::Knob, "F SPEED", [14.13, 7.19, 1.41, 1.15]).p(35),
    row(61210, Widget::Knob, "sharp", [15.54, 7.19, 1.42, 1.15]).p(41),
    row(62010, Widget::MenuButton, "", [11.30, 8.34, 1.89, 1.35]).p(42),
    row(62020, Widget::Knob, "GAIN SCALE", [13.19, 8.34, 1.88, 1.35]).p(43),
    row(62200, Widget::Knob, "MIX", [15.07, 8.34, 1.89, 1.35]).p(37),
    row(63010, Widget::MenuButton, "", [11.30, 9.69, 1.89, 0.65]).p(44),
    row(63020, Widget::MenuButton, "", [11.30, 10.34, 1.89, 0.65]).p(45),
    row(62100, Widget::Knob, "F SCALE", [13.19, 9.69, 1.88, 1.30]).p(36),
    row(63040, Widget::Knob, "FORM SHIFT", [15.07, 9.69, 1.26, 1.30])
        .p(46)
        .w(Size::Flex(2.0)),
    row(63050, Widget::Knob, "mix", [16.33, 9.69, 0.63, 1.30]).p(47),
];

#[cfg(test)]
pub const REFERENCE: Reference = Reference {
    size: [16.96, 10.99],
    settings: &[(11800, 2.0 / 12.0)],
    cases: &[
        Case {
            name: "SAMPLE",
            tab: 0,
            rows: &[
                STRIP,
                row(11100, Widget::Knob, "Pitch", [0.00, 1.25, 2.12, 3.24]).p(3),
                row(11200, Widget::Knob, "Fine Tune", [2.12, 1.25, 2.12, 3.24]).p(4),
                row(11300, Widget::VSlider, "Attack", [4.24, 1.25, 2.12, 3.24]).p(1),
                row(11400, Widget::VSlider, "Decay", [6.36, 1.25, 2.12, 3.24]).p(5),
                row(11500, Widget::VSlider, "Sustain", [8.48, 1.25, 2.12, 3.24]).p(6),
                row(11600, Widget::VSlider, "Release", [10.60, 1.25, 2.12, 3.24]).p(2),
                row(
                    11700,
                    Widget::VSlider,
                    "Slide Time",
                    [12.72, 1.25, 2.12, 3.24],
                )
                .p(7),
                row(11800, Widget::Knob, "PB Range", [14.84, 1.25, 2.12, 3.24]).value("2"),
                row(
                    12100,
                    Widget::TextToggle,
                    "Reverse",
                    [2.00, 4.49, 3.24, 1.00],
                )
                .p(8),
                row(12200, Widget::TextToggle, "Loop", [5.24, 4.49, 3.24, 1.00]).p(9),
                row(
                    12300,
                    Widget::TextToggle,
                    "Legato",
                    [8.48, 4.49, 3.24, 1.00],
                )
                .p(10),
                row(12400, Widget::TextToggle, "Mono", [11.72, 4.49, 3.24, 1.00]).p(11),
                IMAGE_ROWS[0],
                IMAGE_ROWS[1],
                IMAGE_ROWS[2],
                IMAGE_ROWS[3],
                IMAGE_ROWS[4],
                IMAGE_ROWS[5],
                IMAGE_ROWS[6],
                IMAGE_ROWS[7],
                IMAGE_ROWS[8],
                IMAGE_ROWS[9],
                IMAGE_ROWS[10],
                IMAGE_ROWS[11],
                IMAGE_ROWS[12],
                IMAGE_ROWS[13],
                IMAGE_ROWS[14],
                IMAGE_ROWS[15],
                IMAGE_ROWS[16],
                IMAGE_ROWS[17],
            ],
            ..Case::DEFAULT
        },
        Case {
            name: "FILTER",
            tab: 1,
            rows: &[
                STRIP,
                row(21000, Widget::Knob, "Cutoff", [0.00, 1.25, 3.39, 4.24]).p(12),
                row(22000, Widget::Knob, "Resonance", [3.39, 1.25, 3.39, 4.24]).p(13),
                row(23000, Widget::Knob, "Kbd Trk", [6.78, 1.25, 3.39, 4.24]).p(14),
                row(24000, Widget::Knob, "Vel Trk", [10.17, 1.25, 3.39, 4.24]).p(15),
                row(25000, Widget::Spinner, "Filter", [13.56, 1.25, 3.40, 4.24]).p(16),
                IMAGE_ROWS[0],
                IMAGE_ROWS[1],
                IMAGE_ROWS[2],
                IMAGE_ROWS[3],
                IMAGE_ROWS[4],
                IMAGE_ROWS[5],
                IMAGE_ROWS[6],
                IMAGE_ROWS[7],
                IMAGE_ROWS[8],
                IMAGE_ROWS[9],
                IMAGE_ROWS[10],
                IMAGE_ROWS[11],
                IMAGE_ROWS[12],
                IMAGE_ROWS[13],
                IMAGE_ROWS[14],
                IMAGE_ROWS[15],
                IMAGE_ROWS[16],
                IMAGE_ROWS[17],
            ],
            ..Case::DEFAULT
        },
        Case {
            name: "FLT ENV",
            tab: 2,
            rows: &[
                STRIP,
                row(31000, Widget::Knob, "Cutoff", [0.00, 1.25, 2.82, 4.24]).p(12),
                row(32000, Widget::VSlider, "Attack", [2.82, 1.25, 2.83, 4.24]).p(17),
                row(33000, Widget::VSlider, "Decay", [5.65, 1.25, 2.83, 4.24]).p(18),
                row(34000, Widget::VSlider, "Sustain", [8.48, 1.25, 2.82, 4.24]).p(19),
                row(35000, Widget::VSlider, "Release", [11.30, 1.25, 2.83, 4.24]).p(20),
                row(36000, Widget::VSlider, "Amount", [14.13, 1.25, 2.82, 4.24]).p(21),
                IMAGE_ROWS[0],
                IMAGE_ROWS[1],
                IMAGE_ROWS[2],
                IMAGE_ROWS[3],
                IMAGE_ROWS[4],
                IMAGE_ROWS[5],
                IMAGE_ROWS[6],
                IMAGE_ROWS[7],
                IMAGE_ROWS[8],
                IMAGE_ROWS[9],
                IMAGE_ROWS[10],
                IMAGE_ROWS[11],
                IMAGE_ROWS[12],
                IMAGE_ROWS[13],
                IMAGE_ROWS[14],
                IMAGE_ROWS[15],
                IMAGE_ROWS[16],
                IMAGE_ROWS[17],
            ],
            ..Case::DEFAULT
        },
        Case {
            name: "FRQ ENV",
            tab: 3,
            rows: &[
                STRIP,
                row(41000, Widget::VSlider, "Attack", [0.00, 1.25, 3.39, 4.24]).p(22),
                row(42000, Widget::VSlider, "Decay", [3.39, 1.25, 3.39, 4.24]).p(23),
                row(43000, Widget::VSlider, "Sustain", [6.78, 1.25, 3.39, 4.24]).p(24),
                row(44000, Widget::VSlider, "Release", [10.17, 1.25, 3.39, 4.24]).p(25),
                row(45000, Widget::VSlider, "Amount", [13.56, 1.25, 3.40, 4.24]).p(26),
                IMAGE_ROWS[0],
                IMAGE_ROWS[1],
                IMAGE_ROWS[2],
                IMAGE_ROWS[3],
                IMAGE_ROWS[4],
                IMAGE_ROWS[5],
                IMAGE_ROWS[6],
                IMAGE_ROWS[7],
                IMAGE_ROWS[8],
                IMAGE_ROWS[9],
                IMAGE_ROWS[10],
                IMAGE_ROWS[11],
                IMAGE_ROWS[12],
                IMAGE_ROWS[13],
                IMAGE_ROWS[14],
                IMAGE_ROWS[15],
                IMAGE_ROWS[16],
                IMAGE_ROWS[17],
            ],
            ..Case::DEFAULT
        },
        Case {
            name: "LFO Hertz",
            tab: 4,
            rows: &[
                STRIP,
                row(
                    51000,
                    Widget::List(Bar::Right),
                    LFO,
                    [0.00, 1.25, 2.82, 4.24],
                )
                .p(29),
                row(52000, Widget::Knob, "Rate", [2.82, 1.25, 2.83, 4.24]).p(28),
                row(54000, Widget::Spinner, "Shape", [5.65, 1.25, 2.83, 4.24]).p(27),
                row(55000, Widget::Knob, "Attack", [8.48, 1.25, 2.82, 4.24]).p(33),
                row(56000, Widget::Knob, "Amount", [11.30, 1.25, 2.83, 4.24]).p(31),
                row(
                    57000,
                    Widget::Spinner,
                    "Destination",
                    [14.13, 1.25, 2.82, 4.24],
                )
                .p(32),
                IMAGE_ROWS[0],
                IMAGE_ROWS[1],
                IMAGE_ROWS[2],
                IMAGE_ROWS[3],
                IMAGE_ROWS[4],
                IMAGE_ROWS[5],
                IMAGE_ROWS[6],
                IMAGE_ROWS[7],
                IMAGE_ROWS[8],
                IMAGE_ROWS[9],
                IMAGE_ROWS[10],
                IMAGE_ROWS[11],
                IMAGE_ROWS[12],
                IMAGE_ROWS[13],
                IMAGE_ROWS[14],
                IMAGE_ROWS[15],
                IMAGE_ROWS[16],
                IMAGE_ROWS[17],
            ],
            ..Case::DEFAULT
        },
        Case {
            name: "LFO One Shot",
            tab: 4,
            params: &[(29, menu_value(1, 3))],
            rows: &[
                STRIP,
                row(
                    51000,
                    Widget::List(Bar::Right),
                    LFO,
                    [0.00, 1.25, 2.82, 4.24],
                )
                .p(29),
                row(52000, Widget::Knob, "Rate", [2.82, 1.25, 2.83, 4.24]).p(28),
                row(54000, Widget::Spinner, "Shape", [5.65, 1.25, 2.83, 4.24]).p(27),
                row(55000, Widget::Knob, "Attack", [8.48, 1.25, 2.82, 4.24]).p(33),
                row(56000, Widget::Knob, "Amount", [11.30, 1.25, 2.83, 4.24]).p(31),
                row(
                    57000,
                    Widget::Spinner,
                    "Destination",
                    [14.13, 1.25, 2.82, 4.24],
                )
                .p(32),
                IMAGE_ROWS[0],
                IMAGE_ROWS[1],
                IMAGE_ROWS[2],
                IMAGE_ROWS[3],
                IMAGE_ROWS[4],
                IMAGE_ROWS[5],
                IMAGE_ROWS[6],
                IMAGE_ROWS[7],
                IMAGE_ROWS[8],
                IMAGE_ROWS[9],
                IMAGE_ROWS[10],
                IMAGE_ROWS[11],
                IMAGE_ROWS[12],
                IMAGE_ROWS[13],
                IMAGE_ROWS[14],
                IMAGE_ROWS[15],
                IMAGE_ROWS[16],
                IMAGE_ROWS[17],
            ],
            ..Case::DEFAULT
        },
        Case {
            name: "LFO Tmp Sync",
            tab: 4,
            params: &[(29, menu_value(2, 3))],
            rows: &[
                STRIP,
                row(
                    51000,
                    Widget::List(Bar::Right),
                    LFO,
                    [0.00, 1.25, 2.82, 4.24],
                )
                .p(29),
                row(53000, Widget::Spinner, "Rate", [2.82, 1.25, 2.83, 4.24])
                    .p(30)
                    .items_per_column(5),
                row(54000, Widget::Spinner, "Shape", [5.65, 1.25, 2.83, 4.24]).p(27),
                row(55000, Widget::Knob, "Attack", [8.48, 1.25, 2.82, 4.24]).p(33),
                row(56000, Widget::Knob, "Amount", [11.30, 1.25, 2.83, 4.24]).p(31),
                row(
                    57000,
                    Widget::Spinner,
                    "Destination",
                    [14.13, 1.25, 2.82, 4.24],
                )
                .p(32),
                IMAGE_ROWS[0],
                IMAGE_ROWS[1],
                IMAGE_ROWS[2],
                IMAGE_ROWS[3],
                IMAGE_ROWS[4],
                IMAGE_ROWS[5],
                IMAGE_ROWS[6],
                IMAGE_ROWS[7],
                IMAGE_ROWS[8],
                IMAGE_ROWS[9],
                IMAGE_ROWS[10],
                IMAGE_ROWS[11],
                IMAGE_ROWS[12],
                IMAGE_ROWS[13],
                IMAGE_ROWS[14],
                IMAGE_ROWS[15],
                IMAGE_ROWS[16],
                IMAGE_ROWS[17],
            ],
            ..Case::DEFAULT
        },
    ],
};
