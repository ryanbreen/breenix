//! The gallery's pages, in sidebar order. A new part's page is one file here and one line in
//! this list; each file has a `Page` type with `new()`.
macro_rules! pages {
    ($($page:ident),* $(,)?) => {
        $(mod $page;)*
        /// The pages, in sidebar order.
        pub fn all() -> Vec<Box<dyn crate::page::Page>> {
            vec![$(Box::new($page::Page::new())),*]
        }
    };
}

pages! {
    buttons,
    icon_buttons,
    check_boxes,
    radio_buttons,
    switches,
    labels,
    text,
    sliders,
    progress_bars,
    status_lines,
    text_fields,
    lists,
    scroll_bars,
    scroll_views,
    forms,
    split_panes,
    tabs,
    menus,
    context_menus,
    popovers,
    file_picker,
    file_browser,
    drag_and_drop,
    cards,
    theme,
}
