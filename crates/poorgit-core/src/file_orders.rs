//! The orders that a renderer gives to read the files that change between commits in.

use std::collections::HashMap;

use poorgit_git::bstr::BString;

use crate::Command;

/// The commits that files change between, the first being `None` where they are from nothing.
pub type DiffRange = (Option<String>, String);

/// The orders known, or `None` for one that is asked for. The hashes of the commits fix an order,
/// so it is asked for only once.
#[derive(Debug, Default)]
pub struct FileOrders(HashMap<DiffRange, Option<Vec<BString>>>);

/// What there is to do for an order that is wanted.
#[derive(Debug)]
pub enum WantedOrder<'a> {
    Known(&'a [BString]),
    Ask(Box<Command>),
    /// `Event::FilesOrdered` is still to come.
    Asked,
}

impl FileOrders {
    pub fn want(&mut self, range: &DiffRange) -> WantedOrder<'_> {
        if !self.0.contains_key(range) {
            self.0.insert(range.clone(), None);
            let (from, to) = range.clone();
            return WantedOrder::Ask(Box::new(Command::OrderFiles { from, to }));
        }
        match self.0.get(range) {
            Some(Some(paths)) => WantedOrder::Known(paths),
            _ => WantedOrder::Asked,
        }
    }

    /// Takes the answer of `Event::FilesOrdered`. An order that failed is asked for again the next
    /// time that it is wanted.
    pub fn answered(
        &mut self,
        range: DiffRange,
        paths: Result<Vec<String>, String>,
    ) -> Result<Vec<BString>, String> {
        let paths = paths.inspect_err(|_| {
            self.0.remove(&range);
        })?;
        let paths: Vec<_> = paths.into_iter().map(BString::from).collect();
        self.0.insert(range, Some(paths.clone()));
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_for_an_order_once_unless_it_fails() {
        let mut orders = FileOrders::default();
        let range = (Some("a".to_owned()), "b".to_owned());
        assert!(matches!(
            orders.want(&range),
            WantedOrder::Ask(command) if matches!(
                &*command,
                Command::OrderFiles { from: Some(from), to } if from == "a" && to == "b"
            )
        ));
        assert!(matches!(orders.want(&range), WantedOrder::Asked));

        let failed = orders.answered(range.clone(), Err("no order".into()));
        assert_eq!(failed, Err("no order".into()));
        assert!(matches!(orders.want(&range), WantedOrder::Ask(_)));

        let paths = vec![BString::from("z"), "a".into()];
        let answered = orders.answered(range.clone(), Ok(vec!["z".into(), "a".into()]));
        assert_eq!(answered.as_ref(), Ok(&paths));
        assert!(matches!(orders.want(&range), WantedOrder::Known(known) if known == paths));
    }
}
