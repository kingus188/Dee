//! The field list drives both serde and TypeScript. A question mark means
//! omission is allowed. Nullable<T> means an explicit JSON null is allowed.
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::collections::BTreeMap;

pub type Map<T> = BTreeMap<String, T>;
pub type Nullable<T> = Option<T>;

pub(crate) fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

pub(crate) trait Type {
    fn ts() -> String;
}

macro_rules! primitive {
    ($ty:ty, $name:literal) => {
        impl Type for $ty {
            fn ts() -> String {
                $name.into()
            }
        }
    };
}

primitive!(String, "string");
primitive!(serde_json::Number, "number");
primitive!(bool, "boolean");
primitive!(serde_json::Value, "unknown");

impl<T: Type> Type for Vec<T> {
    fn ts() -> String {
        format!("Array<{}>", T::ts())
    }
}

impl<T: Type> Type for Map<T> {
    fn ts() -> String {
        format!("Record<string, {}>", T::ts())
    }
}

impl<T: Type> Type for Nullable<T> {
    fn ts() -> String {
        format!("{} | null", T::ts())
    }
}

impl<T: Type> Type for Box<T> {
    fn ts() -> String {
        T::ts()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReadonlyArray<T>(pub Vec<T>);

impl<T: Type> Type for ReadonlyArray<T> {
    fn ts() -> String {
        format!("ReadonlyArray<{}>", T::ts())
    }
}

// Literal flags such as rollback: false and ok: true are not arbitrary booleans.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flag<const VALUE: bool>;

impl<const VALUE: bool> Type for Flag<VALUE> {
    fn ts() -> String {
        VALUE.to_string()
    }
}

impl<const VALUE: bool> Serialize for Flag<VALUE> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bool(VALUE)
    }
}

impl<'de, const VALUE: bool> Deserialize<'de> for Flag<VALUE> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if bool::deserialize(deserializer)? == VALUE {
            Ok(Self)
        } else {
            Err(de::Error::custom(format!("expected {VALUE}")))
        }
    }
}

pub(crate) fn doc(lines: &[&str]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "/** {} */\n",
        lines
            .iter()
            .map(|line| line.trim())
            .collect::<Vec<_>>()
            .join(" ")
    )
}

// Match serde's rename_all = "camelCase", including raw Rust identifiers.
pub(crate) fn field(name: &str, optional: bool, ty: String, docs: &[&str]) -> String {
    let mut key = String::new();
    let mut uppercase = false;
    for ch in name.trim_start_matches("r#").chars() {
        if ch == '_' {
            uppercase = true;
        } else if uppercase {
            key.push(ch.to_ascii_uppercase());
            uppercase = false;
        } else {
            key.push(ch);
        }
    }
    let suffix = if optional { "?" } else { "" };
    let line = format!("{}{key}{suffix}: {ty};", doc(docs));
    format!("  {}\n", line.replace('\n', "\n  "))
}

macro_rules! define {
    (struct $name:ident {
        $(.. $base:ident: $parent:ty,)?
        $($(#[doc = $doc:literal])* $key:ident $(? : $optional:ty)? $(: $required:ty)?,)*
    }) => {
        #[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct $name {
            $(#[serde(flatten)] pub $base: $parent,)?
            $(
                $(#[doc = $doc])*
                $(
                    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
                    pub $key: $required,
                )?
                $(
                    #[serde(default, deserialize_with = "crate::schema::present", skip_serializing_if = "Option::is_none")]
                    pub $key: Option<$optional>,
                )?
            )*
        }
        impl $name {
            fn body() -> String {
                let mut body = String::new();
                $(body.push_str(&format!("{} & ", <$parent>::ts()));)?
                body.push_str("{\n");
                $(
                    body.push_str(&crate::schema::field(
                        stringify!($key),
                        $(define!(@optional $optional))? $(define!(@required $required))?,
                        $(<$optional>::ts())? $(<$required>::ts())?,
                        &[$($doc),*],
                    ));
                )*
                body.push('}');
                body
            }
        }
    };
    (@optional $ty:ty) => { true };
    (@required $ty:ty) => { false };
    (interface $name:ident { $($fields:tt)* }) => {
        define!(struct $name { $($fields)* });
    };
    (enum $name:ident { $($variant:ident = $wire:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum $name {
            $(#[serde(rename = $wire)] $variant,)+
        }
        impl $name {
            fn body() -> String {
                [$(stringify!($wire)),+].join(" | ")
            }
        }
    };
    (union $name:ident { $($variant:ident($ty:ty)),+ $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        #[serde(untagged)]
        pub enum $name {
            $($variant($ty),)+
        }
        impl $name {
            fn body() -> String {
                [$(<$ty>::ts()),+].join(" | ")
            }
        }
    };
}

// All types are usable from Rust. Only "pub" declarations get named exports
// in the corresponding frontend module. Other types expand inline.
macro_rules! contracts {
    (
        $( @ $module:ident::{ $($import:ident),+ };)*
        $($(#[doc = $doc:literal])* $vis:vis $kind:ident $name:ident { $($body:tt)* })*
    ) => {
        use crate::schema::Type;
        $(use crate::$module::{$($import),+};)*
        $(
            define!($kind $name { $($body)* });
            impl Type for $name {
                fn ts() -> String {
                    if stringify!($vis).is_empty() {
                        Self::body()
                    } else {
                        stringify!($name).into()
                    }
                }
            }
        )*

        pub(crate) fn typescript() -> String {
            let mut output = String::new();
            $(
                let path = stringify!($module).replace('_', "-");
                let names = [$(stringify!($import)),+].join(", ");
                output.push_str(&format!("import type {{ {names} }} from \"./{path}.js\";\n"));
            )*
            $(
                if !stringify!($vis).is_empty() {
                    output.push('\n');
                    output.push_str(&crate::schema::doc(&[$($doc),*]));
                    let name = stringify!($name);
                    let body = $name::body();
                    if stringify!($kind) == "interface" {
                        output.push_str(&format!("export interface {name} {body}\n"));
                    } else {
                        output.push_str(&format!("export type {name} = {body};\n"));
                    }
                }
            )*
            output
        }
    };
}
