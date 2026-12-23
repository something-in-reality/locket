//! The impls that every text type shares: `Name`, and `schema`'s `Hostname` and `TopicName`.

/// Implements the text type `$name`, a newtype of `Cow<'static, str>` whose text `$valid`
/// accepts: `from_static`, which panics with `$invalid` on text that is not valid; `as_str`;
/// parsing through `FromStr` and `TryFrom<String>`, which return `$error` of the rejected text;
/// and the conversions to and comparisons with `str`, `Display`, and postcard's schema of a
/// string, because the value is written as its text.
#[doc(hidden)]
#[macro_export]
macro_rules! text {
    ($name:ident, $valid:path, $invalid:literal, $err:ty, $error:expr) => {
        impl $name {
            /// Returns the value `text`.
            ///
            /// # Panics
            ///
            /// Panics if `text` is not valid. In a constant, this is a compile-time error.
            #[must_use]
            pub const fn from_static(text: &'static str) -> $name {
                assert!($valid(text.as_bytes()), $invalid);
                $name(::std::borrow::Cow::Borrowed(text))
            }

            /// Returns the text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl ::std::str::FromStr for $name {
            type Err = $err;

            fn from_str(text: &str) -> ::std::result::Result<$name, $err> {
                $name::try_from(text.to_owned())
            }
        }

        impl ::std::convert::TryFrom<::std::string::String> for $name {
            type Error = $err;

            /// Parses the text, reusing the `String`.
            fn try_from(text: ::std::string::String) -> ::std::result::Result<$name, $err> {
                if $valid(text.as_bytes()) {
                    Ok($name(::std::borrow::Cow::Owned(text)))
                } else {
                    Err(($error)(text))
                }
            }
        }

        impl ::std::convert::From<$name> for ::std::string::String {
            fn from(value: $name) -> ::std::string::String {
                value.0.into_owned()
            }
        }

        impl ::std::ops::Deref for $name {
            type Target = str;

            fn deref(&self) -> &str {
                &self.0
            }
        }

        impl ::std::convert::AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        /// Allows indexing a map or a set by `&str`. `Eq`, `Ord` and `Hash` agree with those of
        /// `str`, as `Borrow` requires.
        impl ::std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl ::std::cmp::PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                *self.0 == *other
            }
        }

        impl ::std::cmp::PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                *self.0 == **other
            }
        }

        impl ::std::fmt::Display for $name {
            /// Writes the text; `pad` applies the formatter's width and alignment.
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.pad(&self.0)
            }
        }

        impl ::postcard_schema::Schema for $name {
            const SCHEMA: &'static ::postcard_schema::schema::NamedType =
                <::std::string::String as ::postcard_schema::Schema>::SCHEMA;
        }
    };
}
