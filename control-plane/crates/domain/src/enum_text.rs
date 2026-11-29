// Keep the persisted spelling and parse error stable when adding a domain variant.
macro_rules! impl_text_codec {
    ($name:ident, $error_prefix:literal; $($variant:ident => $wire:literal,)+) => {
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(match self {
                    $(Self::$variant => $wire,)+
                })
            }
        }

        impl std::str::FromStr for $name {
            type Err = String;

            fn from_str(input: &str) -> Result<Self, Self::Err> {
                match input {
                    $($wire => Ok(Self::$variant),)+
                    other => Err(format!("{}{other}", $error_prefix)),
                }
            }
        }
    };
}

pub(crate) use impl_text_codec;
