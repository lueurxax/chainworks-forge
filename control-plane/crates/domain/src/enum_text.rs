// Keep a domain enum and its persisted spellings together. Serde retains the
// declaration's own attributes, including historical aliases and variant names.
macro_rules! impl_text_codec {
    (
        $(#[$enum_attr:meta])*
        $visibility:vis enum $name:ident {
            $($(#[$variant_attr:meta])* $variant:ident => $wire:literal,)+
        }
        $(as_str $receiver:tt;)?
        $(all_const($all_name:ident);)?
        $(parse_error($prefix:literal);)?
    ) => {
        $(#[$enum_attr])*
        $visibility enum $name {
            $($(#[$variant_attr])* $variant,)+
        }

        impl $name {
            fn wire_text(&self) -> &'static str {
                match self {
                    $(Self::$variant => $wire,)+
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.wire_text())
            }
        }

        $crate::enum_text::impl_text_codec!(@accessor $name $($receiver)?);
        $crate::enum_text::impl_text_codec!(@all_const $name { $($wire,)+ } $($all_name)?);
        $crate::enum_text::impl_text_codec!(@parser $name { $($variant => $wire,)+ } $($prefix)?);
    };

    (@all_const $name:ident $wires:tt) => {};
    (@all_const $name:ident { $($wire:literal,)+ } $all_name:ident) => {
        impl $name {
            pub const $all_name: &'static [&'static str] = &[$($wire,)+];
        }
    };

    (@accessor $name:ident) => {};
    (@accessor $name:ident (&self)) => {
        impl $name {
            pub fn as_str(&self) -> &'static str {
                self.wire_text()
            }
        }
    };
    (@accessor $name:ident (self)) => {
        impl $name {
            pub fn as_str(self) -> &'static str {
                self.wire_text()
            }
        }
    };

    (@parser $name:ident $variants:tt) => {};
    (@parser $name:ident { $($variant:ident => $wire:literal,)+ } $prefix:literal) => {
        impl std::str::FromStr for $name {
            type Err = String;

            fn from_str(input: &str) -> Result<Self, Self::Err> {
                match input {
                    $($wire => Ok(Self::$variant),)+
                    other => Err(format!("{}{other}", $prefix)),
                }
            }
        }
    };
}

pub(crate) use impl_text_codec;
