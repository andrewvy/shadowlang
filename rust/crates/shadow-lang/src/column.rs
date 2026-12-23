//! What a column of a database holds, by the type of its values. A table keeps such a type in a
//! column that a query can compare and sort, and any other as JSON, which no database compares the
//! way Shadowlang does.

use crate::core::{FieldTypes, is_builtin_typedef};
use shadow_core::ast::{Type, TypeDef};
use std::sync::Arc;

/// How a column holds the values of a type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColumnType {
    Int,
    Text,
    Bool,
    Bytes,
    /// The name of a constructor: these are all, and none takes an argument.
    Name(Arc<[String]>),
    /// What JSON has for a type of std.
    Std(StdType),
    /// An opaque type around one value: that value, as this holds it.
    Around(Shell, Arc<ColumnType>),
}

/// What an opaque type has around its one value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shell {
    /// `opaque type Email = { raw: Text }`
    Field(Arc<str>),
    /// `opaque type Email = Email(Text)`
    Constructor(Arc<str>),
}

/// The types of std that stand for one value: a column holds what `Encode` writes for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StdType {
    /// `2026-11-30`
    Date,
    /// `2026-11-30T09:00:00.000Z`
    Instant,
    /// Milliseconds.
    Duration,
    /// `3.50`
    Dec,
    /// `sha256:<hex>`
    Digest,
    /// `ed25519:<base64url>`
    PublicKey,
}

/// These types by hash, in each version of hashes: all releases of std have the same.
/// `shadow-libs/tests/it/columns.rs` checks that they are.
pub const STD_TYPES: &[(&str, &str, StdType)] = &[
    ("sh1_830206767fc081a9817a0c40c239f020", "Date", StdType::Date),
    ("sh1_b39b03a4a460138e3f9a3a13f63480bf", "Instant", StdType::Instant),
    ("sh1_5f02afadaf2d507c6aa3dd499741ac94", "Duration", StdType::Duration),
    ("sh1_9d4edf5ec75dd3ca2b2c6498c49d4d70", "Dec", StdType::Dec),
    ("sh1_4f70f76b6abf470d7fe59aef8214041b", "Crypto.Digest", StdType::Digest),
    ("sh1_5d2f7d1508528edd47ff997e2c753fac", "Crypto.PublicKey", StdType::PublicKey),
    ("sh2_830206767fc081a9817a0c40c239f0208199a09c969487cd6c8b7a4994dc3c3d", "Date", StdType::Date),
    ("sh2_b39b03a4a460138e3f9a3a13f63480bff36024c136e1de256071dea85bf91aeb", "Instant", StdType::Instant),
    ("sh2_5f02afadaf2d507c6aa3dd499741ac94b2863f85646fce742bace4c88c5a35c7", "Duration", StdType::Duration),
    ("sh2_9d4edf5ec75dd3ca2b2c6498c49d4d706057f8c1b1484c41ded87a1e9d0fa48a", "Dec", StdType::Dec),
    ("sh2_4f70f76b6abf470d7fe59aef8214041bbbaebc333d65a9af33787631ef7f1143", "Crypto.Digest", StdType::Digest),
    ("sh2_5d2f7d1508528edd47ff997e2c753facdba8ee4b36242f31404db086b476cde4", "Crypto.PublicKey", StdType::PublicKey),
];

/// Which of these types has this hash.
pub fn std_type(h: &str) -> Option<StdType> {
    STD_TYPES.iter().find(|(x, ..)| *x == h).map(|(.., t)| *t)
}

/// What a table keeps in place of a value of some types: one other value stands for each.
pub enum StandIn {
    /// For one of std's types above.
    Std(StdType),
    /// For an opaque type around one value: that value, of this type.
    Inner(Shell, Type),
}

/// What stands for the values of `h<args>`, which `d` defines, if anything does.
pub fn stand_in(h: &str, d: &TypeDef, args: &[Type]) -> Option<StandIn> {
    if let Some(t) = std_type(h) {
        return Some(StandIn::Std(t));
    }
    let one = match (&d.record, d.variants.as_deref()) {
        (Some(fields), _) => fields.len() == 1,
        (_, Some([(_, of)])) => of.len() == 1,
        _ => false,
    };
    if !one || d.opaque.is_none() || is_builtin_typedef(h) {
        return None;
    }
    let inside = FieldTypes::of(d, h, args);
    let field = inside.record.into_iter().flatten().map(|(n, of)| StandIn::Inner(Shell::Field(n.into()), of));
    let variant =
        inside.variants.into_iter().flatten().flat_map(|(n, of)| of.into_iter().map(move |of| StandIn::Inner(Shell::Constructor(n.as_str().into()), of)));
    field.chain(variant).next()
}

/// Gives a type's definition by its hash.
type TypeOf<'a, E> = dyn FnMut(&str) -> Result<Option<Arc<TypeDef>>, E> + 'a;

/// How deep opaque types may hold each other: one that holds itself has no values.
const DEEPEST: usize = 8;

impl ColumnType {
    /// How a column holds the values of `t`, if it can. A field that is an `Option` of `t` has the
    /// same column, where `None` is NULL.
    pub fn of<E>(t: &Type, def: &mut TypeOf<E>) -> Result<Option<ColumnType>, E> {
        Self::at(t, def, 0)
    }

    fn at<E>(t: &Type, def: &mut TypeOf<E>, depth: usize) -> Result<Option<ColumnType>, E> {
        let (h, args) = match t {
            Type::Int => return Ok(Some(ColumnType::Int)),
            Type::Text => return Ok(Some(ColumnType::Text)),
            Type::Bool => return Ok(Some(ColumnType::Bool)),
            Type::Named { h, .. } if h == "Bytes" => return Ok(Some(ColumnType::Bytes)),
            Type::Named { h, args } => (h, args.as_deref().unwrap_or_default()),
            _ => return Ok(None),
        };
        let Some(td) = def(h)? else { return Ok(None) };
        if let Some(names) = td.names() {
            return Ok(Some(ColumnType::Name(names.into_iter().map(str::to_string).collect())));
        }
        Ok(match stand_in(h, &td, args) {
            Some(StandIn::Std(t)) => Some(ColumnType::Std(t)),
            Some(StandIn::Inner(shell, of)) if depth < DEEPEST => {
                // The order of constructors is what their own type says, and a query can't ask it here.
                let held = Self::at(&of, def, depth + 1)?.filter(|c| !matches!(c.inner(), ColumnType::Name(_)));
                held.map(|c| ColumnType::Around(shell, Arc::new(c)))
            }
            _ => None,
        })
    }

    /// What is held in the end, past the opaque types around it.
    pub fn inner(&self) -> &ColumnType {
        match self {
            ColumnType::Around(_, c) => c.inner(),
            c => c,
        }
    }
}
