//! What git runs as the sequence editor of a rebase that a native frontend starts, as `poorgit`
//! does of the terminal app's: the frontend's own executable would open another window.

use anyhow::{Result, bail};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(option), Some(todo_file)) if option == poorgit_git::EDIT_TODO_ARG => {
            poorgit_git::edit_todo_file(todo_file.as_ref())
        }
        _ => bail!(
            "usage: poorgit-sequence-editor {} <todo file>",
            poorgit_git::EDIT_TODO_ARG
        ),
    }
}
