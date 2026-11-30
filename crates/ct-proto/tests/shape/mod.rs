//! A serde serializer that records types instead of values.
//!
//! `postcard` writes no type information, so the golden test pins it separately. Names
//! of types, fields and variants are left out of the text: renaming them does not
//! change the wire format.

use std::collections::BTreeSet;
use std::fmt;

use serde::ser::{self, Serialize};

/// Types of one value in encoding order, and the enum variants it contains.
#[derive(Debug, Default)]
pub struct Shape {
    pub text: String,
    pub variants: BTreeSet<(&'static str, &'static str)>,
}

/// Records the shape of `value`.
pub fn of(value: &impl Serialize) -> Shape {
    let mut shape = Shape::default();
    value.serialize(&mut shape).expect("trace");
    shape
}

#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl ser::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

type Result<T = ()> = std::result::Result<T, Error>;

impl Shape {
    // The signature matches the serializer methods that end here.
    #[allow(clippy::unnecessary_wraps)]
    fn token(&mut self, token: &str) -> Result {
        self.text.push_str(token);
        Ok(())
    }

    fn open(&mut self, token: &str) -> Compound<'_> {
        self.text.push_str(token);
        self.text.push('(');
        Compound(self)
    }

    /// Notes the variant for the coverage check and returns its token.
    fn variant(&mut self, name: &'static str, index: u32, variant: &'static str) -> String {
        self.variants.insert((name, variant));
        format!("#{index}")
    }
}

macro_rules! scalars {
    ($($method:ident: $ty:ty),+) => {
        $(fn $method(self, _: $ty) -> Result {
            self.token(stringify!($ty))
        })+
    };
}

impl<'a> ser::Serializer for &'a mut Shape {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Compound<'a>;
    type SerializeTuple = Compound<'a>;
    type SerializeTupleStruct = Compound<'a>;
    type SerializeTupleVariant = Compound<'a>;
    type SerializeMap = Compound<'a>;
    type SerializeStruct = Compound<'a>;
    type SerializeStructVariant = Compound<'a>;

    scalars!(
        serialize_bool: bool,
        serialize_i8: i8,
        serialize_i16: i16,
        serialize_i32: i32,
        serialize_i64: i64,
        serialize_i128: i128,
        serialize_u8: u8,
        serialize_u16: u16,
        serialize_u32: u32,
        serialize_u64: u64,
        serialize_u128: u128,
        serialize_f32: f32,
        serialize_f64: f64,
        serialize_char: char,
        serialize_str: &str,
        serialize_bytes: &[u8]
    );

    fn is_human_readable(&self) -> bool {
        false // as postcard
    }

    fn serialize_none(self) -> Result {
        self.token("none")
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result {
        self.text.push_str("some(");
        value.serialize(&mut *self)?;
        self.token(")")
    }

    fn serialize_unit(self) -> Result {
        self.token("unit")
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result {
        self.token("unit")
    }

    fn serialize_unit_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
    ) -> Result {
        let token = self.variant(name, index, variant);
        self.token(&token)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _: &'static str, value: &T) -> Result {
        let mut inner = self.open("newtype");
        inner.item(value)?;
        inner.close()
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result {
        let token = self.variant(name, index, variant);
        let mut inner = self.open(&token);
        inner.item(value)?;
        inner.close()
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Compound<'a>> {
        Ok(self.open("seq"))
    }

    fn serialize_tuple(self, _: usize) -> Result<Compound<'a>> {
        Ok(self.open("tuple"))
    }

    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Compound<'a>> {
        Ok(self.open("tuple"))
    }

    fn serialize_tuple_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Compound<'a>> {
        let token = self.variant(name, index, variant);
        Ok(self.open(&token))
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Compound<'a>> {
        Ok(self.open("map"))
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Compound<'a>> {
        Ok(self.open("struct"))
    }

    fn serialize_struct_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Compound<'a>> {
        let token = self.variant(name, index, variant);
        Ok(self.open(&token))
    }
}

/// An open bracket: elements or fields follow.
pub struct Compound<'a>(&'a mut Shape);

impl Compound<'_> {
    fn item<T: ?Sized + Serialize>(&mut self, value: &T) -> Result {
        if !self.0.text.ends_with('(') {
            self.0.text.push(',');
        }
        value.serialize(&mut *self.0)
    }

    fn close(self) -> Result {
        self.0.token(")")
    }
}

macro_rules! compound {
    ($($trait:ident: $method:ident),+) => {
        $(impl ser::$trait for Compound<'_> {
            type Ok = ();
            type Error = Error;

            fn $method<T: ?Sized + Serialize>(&mut self, value: &T) -> Result {
                self.item(value)
            }

            fn end(self) -> Result {
                self.close()
            }
        })+
    };
}

compound!(
    SerializeSeq: serialize_element,
    SerializeTuple: serialize_element,
    SerializeTupleStruct: serialize_field,
    SerializeTupleVariant: serialize_field
);

macro_rules! compound_struct {
    ($($trait:ident),+) => {
        $(impl ser::$trait for Compound<'_> {
            type Ok = ();
            type Error = Error;

            fn serialize_field<T: ?Sized + Serialize>(
                &mut self,
                _: &'static str,
                value: &T,
            ) -> Result {
                self.item(value)
            }

            fn end(self) -> Result {
                self.close()
            }
        })+
    };
}

compound_struct!(SerializeStruct, SerializeStructVariant);

impl ser::SerializeMap for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result {
        self.item(key)
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result {
        self.item(value)
    }

    fn end(self) -> Result {
        self.close()
    }
}
