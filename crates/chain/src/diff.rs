//! Compares the types two metadatas give each item we read, by shape and never by type id.
//!
//! Type ids renumber between specs, so each type resolves to a [`Shape`] of field names,
//! primitives, and type names, and two specs agree on an item when every part of it has the
//! same shape. A newtype keeps its name, so `u64` becoming `TaoBalance(u64)` is a change. An
//! event's parts also hold its pallet and variant index, because a raw event starts with them.

use crate::Item;
use scale_info::{Field, PortableRegistry, TypeDef, TypeDefPrimitive, form::PortableForm};
use std::fmt;
use std::iter;
use subxt::Metadata;

/// How an item differs from one metadata to the next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Only the newer metadata declares the item.
    Appeared,
    /// Only the older metadata declares the item.
    Removed,
    /// Both declare it with different shapes. Each part that differs, as `part: old -> new`,
    /// where `none` stands for a part that one side lacks.
    Changed(String),
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Change::Appeared => f.write_str("appeared"),
            Change::Removed => f.write_str("removed"),
            Change::Changed(parts) => f.write_str(parts),
        }
    }
}

/// Returns each of `items` whose shape differs from `old` to `new`, sorted by item.
pub fn changes(old: &Metadata, new: &Metadata, items: &[Item]) -> Vec<(Item, Change)> {
    let mut found: Vec<(Item, Change)> = items
        .iter()
        .filter_map(|&item| {
            let change = match (parts(old, item), parts(new, item)) {
                (None, None) => return None,
                (None, Some(_)) => Change::Appeared,
                (Some(_), None) => Change::Removed,
                (Some(old), Some(new)) => Change::Changed(differing(&old, &new)?),
            };
            Some((item, change))
        })
        .collect();
    found.sort_by_key(|&(item, _)| item);
    found
}

/// A type as its structure: what a decoder depends on, with no type ids.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Shape {
    Primitive(&'static str),
    /// A struct, with the last segment of its type path.
    Composite(String, Fields),
    /// An enum, with the last segment of its type path and each variant's name and fields.
    Variant(String, Vec<(String, Fields)>),
    Sequence(Box<Shape>),
    Array(Box<Shape>, u32),
    Tuple(Vec<Shape>),
    Compact(Box<Shape>),
    BitSequence,
    /// A type shown by name only: the runtime's outer event enum, whose events are items of
    /// their own, or a type inside itself.
    Unexpanded(String),
    /// A type id the registry does not hold.
    Unresolved,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Fields {
    Named(Vec<(String, Shape)>),
    Unnamed(Vec<Shape>),
}

/// One part of an item: the shape of a key, value, input, output, or field, or where an event
/// sits in the runtime's event enum.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Type(Shape),
    /// The pallet's event index and the event's variant index, which a raw event starts with.
    Index(u8, u8),
}

/// The parts of an item, each with a label: a storage entry's keys, with their hashers, and
/// its value, a runtime API method's inputs and output, or an event's index and fields.
type Parts = Vec<(String, Part)>;

/// Returns the parts of `item` in `md`, or `None` when `md` does not declare it.
fn parts(md: &Metadata, item: Item) -> Option<Parts> {
    let mut resolver = Resolver::new(md);
    match item {
        Item::Storage(pallet, entry) => {
            let entry = md.pallet_by_name(pallet)?.storage()?.entry_by_name(entry)?;
            let keys = entry.keys().enumerate().map(|(i, key)| {
                let label = format!("key {} {:?}", i + 1, key.hasher);
                (label, resolver.part(key.key_id))
            });
            let keys: Parts = keys.collect();
            let value = ("value".to_owned(), resolver.part(entry.value_ty()));
            Some(keys.into_iter().chain(iter::once(value)).collect())
        }
        Item::Api(api, method) => {
            let method = md.runtime_api_trait_by_name(api)?.method_by_name(method)?;
            let inputs: Parts = method
                .inputs()
                .map(|input| (input.name.to_string(), resolver.part(input.id)))
                .collect();
            let output = ("output".to_owned(), resolver.part(method.output_ty()));
            Some(inputs.into_iter().chain(iter::once(output)).collect())
        }
        Item::Event(pallet, event) => {
            let pallet = md.pallet_by_name(pallet)?;
            let variant = pallet.event_variants()?.iter().find(|v| v.name == event)?;
            let index = Part::Index(pallet.event_index(), variant.index);
            let fields = variant.fields.iter().enumerate().map(|(i, field)| {
                let label = field.name.clone().unwrap_or_else(|| i.to_string());
                (label, resolver.part(field.ty.id))
            });
            Some(
                iter::once(("index".to_owned(), index))
                    .chain(fields)
                    .collect(),
            )
        }
    }
}

/// Describes each part that differs between `old` and `new`, or `None` when they are equal.
fn differing(old: &Parts, new: &Parts) -> Option<String> {
    if old == new {
        return None;
    }
    let find = |parts: &Parts, label: &str| -> Option<String> {
        let (_, part) = parts.iter().find(|(l, _)| l == label)?;
        Some(part.to_string())
    };
    let labels = |parts: &Parts| -> Vec<String> { parts.iter().map(|(l, _)| l.clone()).collect() };

    let mut seen = Vec::new();
    let mut out = Vec::new();
    for label in labels(old).into_iter().chain(labels(new)) {
        if seen.contains(&label) {
            continue;
        }
        let (was, is) = (find(old, &label), find(new, &label));
        if was != is {
            let none = || "none".to_owned();
            let (was, is) = (was.unwrap_or_else(none), is.unwrap_or_else(none));
            out.push(format!("{label}: {was} -> {is}"));
        }
        seen.push(label);
    }
    if out.is_empty() {
        let (was, is) = (labels(old).join(", "), labels(new).join(", "));
        out.push(format!("order: {was} -> {is}"));
    }
    Some(out.join("; "))
}

/// Resolves type ids of one metadata into shapes.
struct Resolver<'a> {
    types: &'a PortableRegistry,
    outer_event: u32,
    /// The ids being resolved, outermost first, so that a type inside itself stops.
    within: Vec<u32>,
}

impl<'a> Resolver<'a> {
    fn new(md: &'a Metadata) -> Self {
        Self {
            types: md.types(),
            outer_event: md.outer_enums().event_enum_ty(),
            within: Vec::new(),
        }
    }

    fn part(&mut self, id: u32) -> Part {
        Part::Type(self.shape(id))
    }

    fn shape(&mut self, id: u32) -> Shape {
        let Some(ty) = self.types.resolve(id) else {
            return Shape::Unresolved;
        };
        let name = ty.path.segments.last().cloned().unwrap_or_default();
        if id == self.outer_event || self.within.contains(&id) {
            return Shape::Unexpanded(name);
        }

        self.within.push(id);
        let shape = match &ty.type_def {
            TypeDef::Primitive(p) => Shape::Primitive(primitive(p)),
            TypeDef::Composite(c) => Shape::Composite(name, self.fields(&c.fields)),
            TypeDef::Variant(v) => Shape::Variant(
                name,
                v.variants
                    .iter()
                    .map(|v| (v.name.clone(), self.fields(&v.fields)))
                    .collect(),
            ),
            TypeDef::Sequence(s) => Shape::Sequence(Box::new(self.shape(s.type_param.id))),
            TypeDef::Array(a) => Shape::Array(Box::new(self.shape(a.type_param.id)), a.len),
            TypeDef::Tuple(t) => Shape::Tuple(t.fields.iter().map(|f| self.shape(f.id)).collect()),
            TypeDef::Compact(c) => Shape::Compact(Box::new(self.shape(c.type_param.id))),
            TypeDef::BitSequence(_) => Shape::BitSequence,
        };
        self.within.pop();
        shape
    }

    fn fields(&mut self, fields: &[Field<PortableForm>]) -> Fields {
        let named: Option<Vec<String>> = fields.iter().map(|f| f.name.clone()).collect();
        match named {
            Some(names) if !names.is_empty() => Fields::Named(
                names
                    .into_iter()
                    .zip(fields)
                    .map(|(name, f)| (name, self.shape(f.ty.id)))
                    .collect(),
            ),
            _ => Fields::Unnamed(fields.iter().map(|f| self.shape(f.ty.id)).collect()),
        }
    }
}

fn primitive(p: &TypeDefPrimitive) -> &'static str {
    match p {
        TypeDefPrimitive::Bool => "bool",
        TypeDefPrimitive::Char => "char",
        TypeDefPrimitive::Str => "str",
        TypeDefPrimitive::U8 => "u8",
        TypeDefPrimitive::U16 => "u16",
        TypeDefPrimitive::U32 => "u32",
        TypeDefPrimitive::U64 => "u64",
        TypeDefPrimitive::U128 => "u128",
        TypeDefPrimitive::U256 => "u256",
        TypeDefPrimitive::I8 => "i8",
        TypeDefPrimitive::I16 => "i16",
        TypeDefPrimitive::I32 => "i32",
        TypeDefPrimitive::I64 => "i64",
        TypeDefPrimitive::I128 => "i128",
        TypeDefPrimitive::I256 => "i256",
    }
}

/// Writes `items` separated by `sep`.
fn join<T: fmt::Display>(f: &mut fmt::Formatter<'_>, items: &[T], sep: &str) -> fmt::Result {
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            f.write_str(sep)?;
        }
        write!(f, "{item}")?;
    }
    Ok(())
}

impl fmt::Display for Fields {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fields::Unnamed(shapes) if shapes.is_empty() => Ok(()),
            Fields::Unnamed(shapes) => {
                f.write_str("(")?;
                join(f, shapes, ", ")?;
                f.write_str(")")
            }
            Fields::Named(fields) => {
                let fields: Vec<String> = fields.iter().map(|(n, s)| format!("{n}: {s}")).collect();
                f.write_str(" { ")?;
                join(f, &fields, ", ")?;
                f.write_str(" }")
            }
        }
    }
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Part::Type(shape) => write!(f, "{shape}"),
            Part::Index(pallet, variant) => write!(f, "{pallet}/{variant}"),
        }
    }
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Shape::Primitive(p) => f.write_str(p),
            Shape::Composite(name, fields) => write!(f, "{name}{fields}"),
            Shape::Variant(name, variants) => {
                let variants: Vec<String> = variants
                    .iter()
                    .map(|(v, fields)| format!("{v}{fields}"))
                    .collect();
                write!(f, "{name}<")?;
                join(f, &variants, " | ")?;
                f.write_str(">")
            }
            Shape::Sequence(inner) => write!(f, "Vec<{inner}>"),
            Shape::Array(inner, len) => write!(f, "[{inner}; {len}]"),
            Shape::Tuple(shapes) => {
                f.write_str("(")?;
                join(f, shapes, ", ")?;
                f.write_str(")")
            }
            Shape::Compact(inner) => write!(f, "Compact<{inner}>"),
            Shape::BitSequence => f.write_str("BitVec"),
            Shape::Unexpanded(name) => f.write_str(name),
            Shape::Unresolved => f.write_str("?"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use subxt::ext::codec::Decode;

    fn metadata(spec: u32) -> Metadata {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../fixtures/metadata/{spec}.scale"));
        Metadata::decode(&mut fs::read(path).unwrap().as_slice()).unwrap()
    }

    fn change(old: u32, new: u32, item: Item) -> Option<String> {
        let found = changes(&metadata(old), &metadata(new), &[item]);
        found.first().map(|(_, change)| change.to_string())
    }

    #[test]
    fn stake_added_gains_the_fee_at_257() {
        let item = Item::Event("SubtensorModule", "StakeAdded");
        assert_eq!(change(252, 257, item).as_deref(), Some("5: none -> u64"));
    }

    #[test]
    fn basket_summary_loses_weights_after_459() {
        let item = Item::Api("BetaBasketRuntimeApi", "get_all_validator_baskets");
        let change = change(459, 490, item).unwrap();
        let (was, is) = change.split_once(" -> ").unwrap();
        assert!(was.starts_with("output: Vec<BasketSummary {"), "{change}");
        assert!(was.contains("weights: "), "{change}");
        assert!(is.starts_with("Vec<BasketSummary {"), "{change}");
        assert!(!is.contains("weights: "), "{change}");
    }

    #[test]
    fn an_event_that_moves_in_the_enum_changes_index() {
        let item = Item::Event("SubtensorModule", "ColdkeySwapped");
        assert_eq!(
            change(244, 252, item).as_deref(),
            Some("index: 7/65 -> 7/63")
        );
    }

    #[test]
    fn delegates_becomes_per_u16_at_432() {
        let item = Item::Storage("SubtensorModule", "Delegates");
        assert_eq!(
            change(424, 432, item).as_deref(),
            Some("value: u16 -> PerU16(u16)")
        );
    }

    #[test]
    fn an_item_one_side_lacks_appears_or_is_removed() {
        let item = Item::Api("SwapRuntimeApi", "current_alpha_price_all");
        let (old, new) = (metadata(385), metadata(391));
        assert_eq!(changes(&old, &new, &[item]), [(item, Change::Appeared)]);
        assert_eq!(changes(&new, &old, &[item]), [(item, Change::Removed)]);
        assert_eq!(changes(&old, &old, &[item]), []);
    }

    #[test]
    fn same_metadata_has_no_changes() {
        let md = metadata(490);
        assert_eq!(changes(&md, &md, crate::items::READS), []);
        assert_eq!(changes(&md, &md, crate::items::EVENTS), []);
    }

    #[test]
    fn changes_are_sorted_by_item() {
        let items = [
            Item::Event("SubtensorModule", "StakeAdded"),
            Item::Storage("SubtensorModule", "Delegates"),
            Item::Api("SwapRuntimeApi", "current_alpha_price"),
        ];
        let found: Vec<Item> = changes(&metadata(424), &metadata(432), &items)
            .into_iter()
            .map(|(item, _)| item)
            .collect();
        let mut sorted = found.clone();
        sorted.sort();
        assert_eq!(found, sorted);
        assert_eq!(found.len(), 3);
    }

    #[test]
    fn a_type_inside_itself_stops_at_its_name() {
        use scale_info::{MetaType, Path as TypePath, Registry, Type, TypeInfo, build::Fields};

        struct Tree;
        impl TypeInfo for Tree {
            type Identity = Self;
            fn type_info() -> Type {
                Type::builder()
                    .path(TypePath::new("Tree", module_path!()))
                    .composite(Fields::named().field(|f| f.ty::<Vec<Tree>>().name("children")))
            }
        }

        let mut registry = Registry::new();
        let id = registry.register_type(&MetaType::new::<Tree>()).id;
        let types = PortableRegistry::from(registry);
        let mut resolver = Resolver {
            types: &types,
            outer_event: u32::MAX,
            within: Vec::new(),
        };
        assert_eq!(
            resolver.shape(id).to_string(),
            "Tree { children: Vec<Tree> }"
        );
    }
}
