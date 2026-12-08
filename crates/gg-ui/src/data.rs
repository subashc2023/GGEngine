//! A UI's data as code sets it: a slot for each name its file declares.
//!
//! Package B writes this module. What's here compiles and does nothing: the data stays the file's.

use std::fmt;
use std::marker::PhantomData;

use crate::diag::Warnings;
use crate::host::{Data, Key};
use crate::template::{Template, Values};

/// A UI's slots, each with its value and a version that moves as the value does.
#[derive(Debug, Default)]
pub(crate) struct Model {}

impl Model {
    /// The slots of `template`, at their defaults.
    pub(crate) fn new(_template: &Template) -> Self {
        Self {}
    }

    /// Whether a list's keys changed since the tree was built, so it's to be built again.
    pub(crate) fn stale(&self) -> bool {
        false
    }

    /// See [`Ui::set`](crate::Ui::set).
    ///
    /// A file read again may declare a name that the tree's doesn't yet. So hold `ui.unbound` until
    /// the next rebind, which comes after any rebuild.
    ///
    /// Text given to a slot that holds an image names one. After a widget bound to the slot took
    /// input, the next set counts as a change even if the value is the same
    /// ([`tree::touched`](crate::tree::touched)).
    pub(crate) fn set(&mut self, _name: &str, _value: Data<'_>, _warnings: &mut Warnings) {}

    /// See [`Ui::set_fmt`](crate::Ui::set_fmt).
    pub(crate) fn set_fmt(
        &mut self,
        _name: &str,
        _value: fmt::Arguments<'_>,
        _warnings: &mut Warnings,
    ) {
    }

    /// See [`Ui::list`](crate::Ui::list).
    pub(crate) fn list<'a>(
        &'a mut self,
        _name: &str,
        _warnings: &'a mut Warnings,
    ) -> ListWriter<'a> {
        ListWriter { list: PhantomData }
    }
}

impl Values for Model {
    fn slot(&self, _slot: u16) -> Data<'_> {
        Data::Number(0.0)
    }

    fn field(&self, _list: u16, _item: u32, _field: u16) -> Data<'_> {
        Data::Number(0.0)
    }

    fn key(&self, _list: u16, _item: u32) -> Key<'_> {
        Key::Number(0)
    }
}

/// Writes a list whole, as [`Ui::list`](crate::Ui::list) says. Dropping it ends the list.
#[derive(Debug)]
pub struct ListWriter<'a> {
    list: PhantomData<(&'a mut Model, &'a mut Warnings)>,
}

impl<'a> ListWriter<'a> {
    /// Adds an item after those given. `key` tells it from the others.
    ///
    /// A second item of one key is dropped, and warns `ui.duplicate_key` once.
    pub fn item<'k>(&mut self, _key: impl Into<Key<'k>>) -> ItemWriter<'_, 'a> {
        ItemWriter { item: PhantomData }
    }
}

/// Sets the fields of an item just added. A field left out takes the value of the first item in the
/// file's `data`.
#[derive(Debug)]
pub struct ItemWriter<'w, 'a> {
    item: PhantomData<&'w mut ListWriter<'a>>,
}

impl ItemWriter<'_, '_> {
    /// Sets `field`, as [`Ui::set`](crate::Ui::set) sets a name.
    pub fn set<'v>(self, _field: &str, _value: impl Into<Data<'v>>) -> Self {
        self
    }

    /// Sets `field` to text written from `value`.
    pub fn set_fmt(self, _field: &str, _value: fmt::Arguments<'_>) -> Self {
        self
    }
}
