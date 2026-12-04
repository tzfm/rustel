//! Shared QuickJS value, property, call, and function-descriptor helpers.

use std::ffi::CString;

use rquickjs::{
    Coerced, Ctx, FromJs, Function,
    function::{Args, This},
    object::Property,
};

use crate::throw_type_error;

pub(crate) fn undefined<'js>(ctx: &Ctx<'js>) -> rquickjs::Value<'js> {
    rquickjs::Value::new_undefined(ctx.clone())
}

pub(crate) fn argument<'js>(
    ctx: &Ctx<'js>,
    args: &[rquickjs::Value<'js>],
    index: usize,
) -> rquickjs::Value<'js> {
    args.get(index).cloned().unwrap_or_else(|| undefined(ctx))
}

pub(crate) fn to_object<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Object<'js>> {
    if value.is_null() || value.is_undefined() {
        return Err(throw_type_error(
            ctx,
            "Cannot convert undefined or null to object",
        ));
    }
    if let Some(object) = value.as_object() {
        return Ok(object.clone());
    }
    let constructor: Function = ctx.globals().get("Object")?;
    constructor.call((value,))
}

/// Raw QuickJS property lookup (`JS_GetPropertyStr`) without consulting
/// `globalThis.Object`.
pub(crate) fn get_property<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
    name: &str,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let name = CString::new(name).map_err(rquickjs::Error::InvalidString)?;
    let raw = unsafe {
        rquickjs::qjs::JS_GetPropertyStr(ctx.as_raw().as_ptr(), value.as_raw(), name.as_ptr())
    };
    if raw.tag == i64::from(rquickjs::qjs::JS_TAG_EXCEPTION) {
        Err(rquickjs::Error::Exception)
    } else {
        Ok(unsafe { rquickjs::Value::from_raw(ctx.clone(), raw) })
    }
}

/// Property lookup via `to_object(ctx, value)?.get(name)`.
pub(crate) fn get<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
    name: &str,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    to_object(ctx, value)?.get(name)
}

pub(crate) fn method<'js>(
    ctx: &Ctx<'js>,
    value: &rquickjs::Value<'js>,
    name: &str,
) -> rquickjs::Result<Function<'js>> {
    to_object(ctx, value.clone())?.get(name)
}

pub(crate) fn call_with_this<'js>(
    function: &Function<'js>,
    this: rquickjs::Value<'js>,
    values: impl IntoIterator<Item = rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let mut args = Args::new_unsized(function.ctx().clone());
    args.this(this)?;
    args.push_args(values)?;
    args.apply(function)
}

pub(crate) fn call_method<'js>(
    ctx: &Ctx<'js>,
    receiver: rquickjs::Value<'js>,
    name: &str,
    values: impl IntoIterator<Item = rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let function = method(ctx, &receiver, name)?;
    call_with_this(&function, receiver, values)
}

pub(crate) fn array<'js>(
    ctx: &Ctx<'js>,
    values: impl IntoIterator<Item = rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Array<'js>> {
    let array = rquickjs::Array::new(ctx.clone())?;
    for (index, value) in values.into_iter().enumerate() {
        array.set(index, value)?;
    }
    Ok(array)
}

pub(crate) fn truthy<'js>(ctx: &Ctx<'js>, value: rquickjs::Value<'js>) -> rquickjs::Result<bool> {
    Ok(Coerced::<bool>::from_js(ctx, value)?.0)
}

pub(crate) fn to_number<'js>(ctx: &Ctx<'js>, value: rquickjs::Value<'js>) -> rquickjs::Result<f64> {
    Ok(Coerced::<f64>::from_js(ctx, value)?.0)
}

pub(crate) fn to_string<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<String> {
    Ok(Coerced::<String>::from_js(ctx, value)?.0)
}

pub(crate) fn copy_enumerable<'js>(
    ctx: &Ctx<'js>,
    target: &rquickjs::Object<'js>,
    source: rquickjs::Value<'js>,
) -> rquickjs::Result<()> {
    if source.is_null() || source.is_undefined() {
        return Ok(());
    }
    let source = to_object(ctx, source)?;
    let filter = rquickjs::object::Filter::new()
        .string()
        .symbol()
        .enum_only();
    for key in source.own_keys::<rquickjs::Atom>(filter) {
        let key = key?;
        let value: rquickjs::Value = source.get(key.clone())?;
        target.set(key, value)?;
    }
    Ok(())
}

pub(crate) fn configure_function(
    function: &Function<'_>,
    name: &str,
    length: usize,
    constructible: bool,
) -> rquickjs::Result<()> {
    function.set_name(name)?;
    function.set_length(length)?;
    finish_configure_function(function, constructible)
}

/// Like [`configure_function`], removing existing `length` and `name`
/// properties first so a previously configured function can be renamed cleanly.
pub(crate) fn reconfigure_function(
    function: &Function<'_>,
    name: &str,
    length: usize,
    constructible: bool,
) -> rquickjs::Result<()> {
    function.as_inner().remove("length")?;
    function.as_inner().remove("name")?;
    function.set_length(length)?;
    function.set_name(name)?;
    finish_configure_function(function, constructible)
}

fn finish_configure_function(function: &Function<'_>, constructible: bool) -> rquickjs::Result<()> {
    function.set_constructor(constructible);
    if !constructible {
        return Ok(());
    }
    let prototype = rquickjs::Object::new(function.ctx().clone())?;
    prototype.prop(
        "constructor",
        Property::from(function.clone()).writable().configurable(),
    )?;
    function
        .as_inner()
        .prop("prototype", Property::from(prototype).writable())
}

pub(crate) fn define_method<'js>(
    prototype: &rquickjs::Object<'js>,
    prop_name: &str,
    function_name: &str,
    length: usize,
    constructible: bool,
    function: Function<'js>,
) -> rquickjs::Result<()> {
    configure_function(&function, function_name, length, constructible)?;
    prototype.prop(
        prop_name,
        Property::from(function).writable().configurable(),
    )
}

pub(crate) fn define_accessor<'js>(
    ctx: &Ctx<'js>,
    target: &rquickjs::Object<'js>,
    name: &str,
    getter: Option<Function<'js>>,
    setter: Option<Function<'js>>,
    configurable: bool,
) -> rquickjs::Result<()> {
    let descriptor = rquickjs::Object::new(ctx.clone())?;
    if let Some(getter) = getter {
        descriptor.set("get", getter)?;
    }
    if let Some(setter) = setter {
        descriptor.set("set", setter)?;
    }
    descriptor.set("configurable", configurable)?;
    let object: rquickjs::Object = ctx.globals().get("Object")?;
    let define: Function = object.get("defineProperty")?;
    call_with_this(
        &define,
        object.into_value(),
        [
            target.clone().into_value(),
            rquickjs::String::from_str(ctx.clone(), name)?.into_value(),
            descriptor.into_value(),
        ],
    )?;
    Ok(())
}

pub(crate) fn define_reserved<'js, K>(
    target: &rquickjs::Object<'js>,
    name: K,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<()>
where
    K: rquickjs::IntoAtom<'js>,
{
    target.prop(name, Property::from(value))
}

pub(crate) fn resolved_undefined<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<rquickjs::Value<'js>> {
    let promise: rquickjs::Object = ctx.globals().get("Promise")?;
    let resolve: Function = promise.get("resolve")?;
    resolve.call((This(promise),))
}

pub(crate) fn resolved_with<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let promise: rquickjs::Object = ctx.globals().get("Promise")?;
    let resolve: Function = promise.get("resolve")?;
    resolve.call((This(promise), value))
}

/// JavaScript strict equality (`===`, `JS_IsStrictEqual`).
pub(crate) fn strict_equal(
    ctx: &Ctx<'_>,
    left: &rquickjs::Value<'_>,
    right: &rquickjs::Value<'_>,
) -> bool {
    // SAFETY: both values belong to the live `ctx`; `JS_IsStrictEqual` borrows
    // both `JSValueConst` operands without freeing, allocating, or invoking JS.
    unsafe { rquickjs::qjs::JS_IsStrictEqual(ctx.as_raw().as_ptr(), left.as_raw(), right.as_raw()) }
}

/// JavaScript `Object.is` (`JS_IsSameValue`).
///
/// Unlike `rquickjs::Value::eq`, which compares all 64 bits of `JSValueUnion`
/// even for 32-bit immediate tags (whose upper 32 bits can hold uninitialized
/// stack bytes on 64-bit targets), `JS_IsSameValue` reads only the valid
/// payload for each tag.
pub(crate) fn same_value(
    ctx: &Ctx<'_>,
    left: &rquickjs::Value<'_>,
    right: &rquickjs::Value<'_>,
) -> bool {
    // SAFETY: `ctx`, `left`, and `right` belong to one live runtime and
    // `JS_IsSameValue` borrows both `JSValueConst` operands without freeing
    // or allocating.
    unsafe { rquickjs::qjs::JS_IsSameValue(ctx.as_raw().as_ptr(), left.as_raw(), right.as_raw()) }
}

/// JavaScript abstract equality (`==`, `JS_IsEqual`).
pub(crate) fn loose_equal(
    ctx: &Ctx<'_>,
    left: &rquickjs::Value<'_>,
    right: &rquickjs::Value<'_>,
) -> rquickjs::Result<bool> {
    let result =
        unsafe { rquickjs::qjs::JS_IsEqual(ctx.as_raw().as_ptr(), left.as_raw(), right.as_raw()) };
    if result < 0 {
        Err(rquickjs::Error::Exception)
    } else {
        Ok(result != 0)
    }
}

/// One own property, read without running a getter or a proxy trap of the
/// object's prototype chain.
pub(crate) struct OwnProperty<'js> {
    flags: i32,
    pub(crate) value: rquickjs::Value<'js>,
    pub(crate) getter: rquickjs::Value<'js>,
    pub(crate) setter: rquickjs::Value<'js>,
}

impl OwnProperty<'_> {
    pub(crate) fn is_accessor(&self) -> bool {
        self.flags & rquickjs::qjs::JS_PROP_GETSET as i32 != 0
    }

    pub(crate) fn is_writable(&self) -> bool {
        self.flags & rquickjs::qjs::JS_PROP_WRITABLE as i32 != 0
    }

    pub(crate) fn is_configurable(&self) -> bool {
        self.flags & rquickjs::qjs::JS_PROP_CONFIGURABLE as i32 != 0
    }

    pub(crate) fn is_enumerable(&self) -> bool {
        self.flags & rquickjs::qjs::JS_PROP_ENUMERABLE as i32 != 0
    }
}

/// The own property `name` of `object`, if it has one.
pub(crate) fn own_property<'js>(
    ctx: &Ctx<'js>,
    object: &rquickjs::Object<'js>,
    name: &str,
) -> rquickjs::Result<Option<OwnProperty<'js>>> {
    let raw = ctx.as_raw().as_ptr();
    let atom = unsafe { rquickjs::qjs::JS_NewAtomLen(raw, name.as_ptr().cast(), name.len() as _) };
    if atom == rquickjs::qjs::JS_ATOM_NULL {
        return Err(rquickjs::Error::Allocation);
    }
    let mut descriptor = std::mem::MaybeUninit::<rquickjs::qjs::JSPropertyDescriptor>::uninit();
    let status = unsafe {
        rquickjs::qjs::JS_GetOwnProperty(raw, descriptor.as_mut_ptr(), object.as_raw(), atom)
    };
    unsafe { rquickjs::qjs::JS_FreeAtom(raw, atom) };
    match status {
        0 => Ok(None),
        status if status < 0 => Err(rquickjs::Error::Exception),
        _ => {
            // SAFETY: a found property fills the whole descriptor, and its
            // three values are owned by the caller from here on.
            let descriptor = unsafe { descriptor.assume_init() };
            Ok(Some(unsafe {
                OwnProperty {
                    flags: descriptor.flags,
                    value: rquickjs::Value::from_raw(ctx.clone(), descriptor.value),
                    getter: rquickjs::Value::from_raw(ctx.clone(), descriptor.getter),
                    setter: rquickjs::Value::from_raw(ctx.clone(), descriptor.setter),
                }
            }))
        }
    }
}

pub(crate) fn has_own_property(
    ctx: &Ctx<'_>,
    object: &rquickjs::Object<'_>,
    name: &str,
) -> rquickjs::Result<bool> {
    let raw = ctx.as_raw().as_ptr();
    let atom = unsafe { rquickjs::qjs::JS_NewAtomLen(raw, name.as_ptr().cast(), name.len() as _) };
    if atom == rquickjs::qjs::JS_ATOM_NULL {
        return Err(rquickjs::Error::Allocation);
    }
    let status = unsafe {
        rquickjs::qjs::JS_GetOwnProperty(raw, std::ptr::null_mut(), object.as_raw(), atom)
    };
    unsafe { rquickjs::qjs::JS_FreeAtom(raw, atom) };
    match status {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(rquickjs::Error::Exception),
    }
}
