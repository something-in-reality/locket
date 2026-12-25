//! What every text type shares: `Name`, and `schema`'s `Hostname`, `TopicName` and `Interface`. A type that is
//! given `$invalid`, the words for an invalid constant, has `from_static`.

#[doc(hidden)]
#[macro_export]
macro_rules! text {
    ($name:ident, $valid:path, $invalid:literal, $err:ty, $error:expr) => {
        impl $name {
            #[must_use]
            pub const fn from_static(text: &'static str) -> $name {
                assert!($valid(text), $invalid);
                $name(::std::borrow::Cow::Borrowed(text))
            }
        }

        $crate::text!($name, $valid, $err, $error);
    };
    ($name:ident, $valid:path, $err:ty, $error:expr) => {
        impl $name {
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

            fn try_from(text: ::std::string::String) -> ::std::result::Result<$name, $err> {
                if $valid(&text) {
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
