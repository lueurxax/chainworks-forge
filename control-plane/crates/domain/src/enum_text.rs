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
        $(test_pairs($pairs_name:ident);)?
        $(parse_error($prefix:literal);)?
        $(parse_error_auto($auto_prefix:literal);)?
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
        $crate::enum_text::impl_text_codec!(@test_pairs $name { $($variant => $wire,)+ } $($pairs_name)?);
        $crate::enum_text::impl_text_codec!(@parser $name { $($variant => $wire,)+ } $($prefix)?);
        $crate::enum_text::impl_text_codec!(@parser_auto $name { $($variant => $wire,)+ } $($auto_prefix)?);
    };

    (@all_const $name:ident $wires:tt) => {};
    (@all_const $name:ident { $($wire:literal,)+ } $all_name:ident) => {
        impl $name {
            pub const $all_name: &'static [&'static str] = &[$($wire,)+];
        }
    };

    (@test_pairs $name:ident $variants:tt) => {};
    (@test_pairs $name:ident { $($variant:ident => $wire:literal,)+ } $pairs_name:ident) => {
        #[cfg(test)]
        impl $name {
            #[allow(dead_code)]
            const $pairs_name: &'static [(Self, &'static str)] = &[$((Self::$variant, $wire),)+];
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

    (@parser_auto $name:ident $variants:tt) => {};
    (@parser_auto $name:ident { $($variant:ident => $wire:literal,)+ } $prefix:literal) => {
        impl std::str::FromStr for $name {
            type Err = String;

            fn from_str(input: &str) -> Result<Self, Self::Err> {
                match input {
                    $($wire => Ok(Self::$variant),)+
                    other => Err(format!("{}{}: {other}", $prefix, stringify!($name))),
                }
            }
        }
    };
}

macro_rules! shared_items {
    ([$($shared:tt)*] ;) => {};
    (
        [$($shared:tt)*] ;
        $(#[$m:meta])* pub struct $name:ident { $($body:tt)* }
        $($rest:tt)*
    ) => {
        $($shared)*
        $(#[$m])*
        pub struct $name { $($body)* }
        $crate::enum_text::shared_items!([$($shared)*] ; $($rest)*);
    };
    (
        [$($shared:tt)*] ;
        $(#[$m:meta])* pub enum $name:ident { $($body:tt)* }
        $($rest:tt)*
    ) => {
        $($shared)*
        $(#[$m])*
        pub enum $name { $($body)* }
        $crate::enum_text::shared_items!([$($shared)*] ; $($rest)*);
    };
}

macro_rules! text_enums {
    ([$($shared:tt)*] [$($opts:tt)*] ;) => {};
    (
        [$($shared:tt)*] [$($opts:tt)*] ;
        $(#[$m:meta])* pub enum $name:ident {
            $($(#[$vm:meta])* $variant:ident => $wire:literal),+ $(,)?
        }
        $($rest:tt)*
    ) => {
        $crate::enum_text::impl_text_codec! {
            $($shared)*
            $(#[$m])*
            pub enum $name {
                $($(#[$vm])* $variant => $wire,)+
            }
            $($opts)*
        }
        $crate::enum_text::text_enums!([$($shared)*] [$($opts)*] ; $($rest)*);
    };
}

pub(crate) use impl_text_codec;
pub(crate) use shared_items;
pub(crate) use text_enums;
