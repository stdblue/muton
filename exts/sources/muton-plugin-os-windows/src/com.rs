use mutonse::value::Value;

#[cfg(windows)]
mod imp {
    use std::collections::BTreeMap;
    use std::ffi::{c_void, OsStr};
    use std::mem::zeroed;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::sync::{mpsc, OnceLock};
    use std::thread;

    use mutonse::value::Value;
    use windows_sys::core::{GUID, HRESULT, PCWSTR};
    use windows_sys::Win32::Foundation::{
        SysAllocString, SysFreeString, SysStringLen, S_FALSE, S_OK, VARIANT_FALSE, VARIANT_TRUE,
    };
    use windows_sys::Win32::System::Com::{
        CLSIDFromProgID, CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL,
        COINIT_APARTMENTTHREADED, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT,
        DISPPARAMS, EXCEPINFO,
    };
    use windows_sys::Win32::System::Ole::{
        SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
        DISPID_NEWENUM, DISPID_PROPERTYPUT,
    };
    use windows_sys::Win32::System::Variant::{
        VariantClear, VariantInit, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_DISPATCH, VT_EMPTY,
        VT_I2, VT_I4, VT_I8, VT_NULL, VT_R4, VT_R8, VT_UI1, VT_UI2, VT_UI4, VT_UI8, VT_UNKNOWN,
        VT_VARIANT,
    };

    use crate::winapi::json_escape;

    const IID_IDISPATCH: GUID = GUID::from_u128(0x00020400_0000_0000_C000_000000000046);
    const IID_IENUMVARIANT: GUID = GUID::from_u128(0x00020404_0000_0000_C000_000000000046);
    const GUID_NULL: GUID = GUID::from_u128(0);
    const LOCALE_USER_DEFAULT: u32 = 0x0400;

    #[repr(C)]
    struct IUnknownVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct IDispatchVtbl {
        unknown: IUnknownVtbl,
        get_type_info_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
        get_type_info: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HRESULT,
        get_ids_of_names: unsafe extern "system" fn(
            *mut c_void,
            *const GUID,
            *const PCWSTR,
            u32,
            u32,
            *mut i32,
        ) -> HRESULT,
        invoke: unsafe extern "system" fn(
            *mut c_void,
            i32,
            *const GUID,
            u32,
            u16,
            *const DISPPARAMS,
            *mut VARIANT,
            *mut EXCEPINFO,
            *mut u32,
        ) -> HRESULT,
    }

    #[repr(C)]
    struct IEnumVariantVtbl {
        unknown: IUnknownVtbl,
        next: unsafe extern "system" fn(*mut c_void, u32, *mut VARIANT, *mut u32) -> HRESULT,
        skip: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
        reset: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        clone: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    }

    struct ComPtr(*mut c_void);

    impl ComPtr {
        unsafe fn add_ref(&self) {
            if !self.0.is_null() {
                let vtbl = unsafe { *(self.0 as *const *const IUnknownVtbl) };
                unsafe { ((*vtbl).add_ref)(self.0) };
            }
        }

        unsafe fn query_interface(&self, iid: &GUID) -> Result<ComPtr, HRESULT> {
            let mut out: *mut c_void = null_mut();
            let vtbl = unsafe { *(self.0 as *const *const IUnknownVtbl) };
            let hr = unsafe { ((*vtbl).query_interface)(self.0, iid, &mut out) };
            if hr >= 0 && !out.is_null() {
                Ok(ComPtr(out))
            } else {
                Err(hr)
            }
        }
    }

    impl Drop for ComPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                let vtbl = unsafe { *(self.0 as *const *const IUnknownVtbl) };
                unsafe { ((*vtbl).release)(self.0) };
                self.0 = null_mut();
            }
        }
    }

    struct VariantGuard(VARIANT);

    impl VariantGuard {
        fn empty() -> Self {
            let mut v: VARIANT = unsafe { zeroed() };
            unsafe { VariantInit(&mut v) };
            Self(v)
        }
    }

    impl Drop for VariantGuard {
        fn drop(&mut self) {
            unsafe {
                VariantClear(&mut self.0);
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    unsafe fn bstr_to_string(bstr: *const u16) -> String {
        if bstr.is_null() {
            return String::new();
        }
        let len = unsafe { SysStringLen(bstr) } as usize;
        let slice = unsafe { std::slice::from_raw_parts(bstr, len) };
        String::from_utf16_lossy(slice)
    }

    fn alloc_bstr(s: &str) -> *const u16 {
        let w = to_wide(s);
        unsafe { SysAllocString(w.as_ptr()) }
    }

    fn fmt_hr(ctx: &str, hr: HRESULT) -> String {
        format!("{ctx}: HRESULT 0x{:08X}", hr as u32)
    }

    fn extract_excepinfo(excep: &mut EXCEPINFO) -> Option<String> {
        let src = unsafe { bstr_to_string(excep.bstrSource) };
        let desc = unsafe { bstr_to_string(excep.bstrDescription) };
        unsafe {
            if !excep.bstrSource.is_null() {
                SysFreeString(excep.bstrSource);
                excep.bstrSource = null_mut();
            }
            if !excep.bstrDescription.is_null() {
                SysFreeString(excep.bstrDescription);
                excep.bstrDescription = null_mut();
            }
            if !excep.bstrHelpFile.is_null() {
                SysFreeString(excep.bstrHelpFile);
                excep.bstrHelpFile = null_mut();
            }
        }
        match (src.is_empty(), desc.is_empty()) {
            (false, false) => Some(format!("{src}: {desc}")),
            (true, false) => Some(desc),
            (false, true) => Some(src),
            (true, true) => None,
        }
    }

    fn disp_get_id(disp: &ComPtr, name: &str) -> Result<i32, String> {
        let w = to_wide(name);
        let ptr: PCWSTR = w.as_ptr();
        let mut dispid: i32 = 0;
        let vtbl = unsafe { *(disp.0 as *const *const IDispatchVtbl) };
        let hr = unsafe {
            ((*vtbl).get_ids_of_names)(disp.0, &GUID_NULL, &ptr, 1, LOCALE_USER_DEFAULT, &mut dispid)
        };
        if hr < 0 {
            return Err(fmt_hr(&format!("IDispatch::GetIDsOfNames('{name}')"), hr));
        }
        Ok(dispid)
    }

    fn value_to_variant(val: &Value, table: &BTreeMap<u64, ComEntry>) -> Result<VariantGuard, String> {
        let mut vg = VariantGuard::empty();
        match val {
            Value::Null => {
                vg.0.Anonymous.Anonymous.vt = VT_NULL;
            }
            Value::Bool(b) => {
                vg.0.Anonymous.Anonymous.vt = VT_BOOL;
                vg.0.Anonymous.Anonymous.Anonymous.boolVal = if *b {
                    VARIANT_TRUE
                } else {
                    VARIANT_FALSE
                };
            }
            Value::Int(n) => {
                if *n >= i32::MIN as i64 && *n <= i32::MAX as i64 {
                    vg.0.Anonymous.Anonymous.vt = VT_I4;
                    vg.0.Anonymous.Anonymous.Anonymous.lVal = *n as i32;
                } else {
                    vg.0.Anonymous.Anonymous.vt = VT_I8;
                    vg.0.Anonymous.Anonymous.Anonymous.llVal = *n;
                }
            }
            Value::Float(f) => {
                vg.0.Anonymous.Anonymous.vt = VT_R8;
                vg.0.Anonymous.Anonymous.Anonymous.dblVal = *f;
            }
            Value::String(s) => {
                if let Some(rest) = s.strip_prefix("com:") {
                    if let Ok(id) = rest.parse::<u64>() {
                        if let Some(entry) = table.get(&id) {
                            unsafe { entry.disp.add_ref() };
                            vg.0.Anonymous.Anonymous.vt = VT_DISPATCH;
                            vg.0.Anonymous.Anonymous.Anonymous.pdispVal = entry.disp.0;
                            return Ok(vg);
                        }
                    }
                }
                let bstr = alloc_bstr(s);
                vg.0.Anonymous.Anonymous.vt = VT_BSTR;
                vg.0.Anonymous.Anonymous.Anonymous.bstrVal = bstr;
            }
            Value::Array(_) => {
                return Err("passing arrays directly as COM VARIANT arguments is not yet supported".to_string());
            }
        }
        Ok(vg)
    }

    fn variant_to_value(
        var: &VARIANT,
        table: &mut BTreeMap<u64, ComEntry>,
        next_id: &mut u64,
        label: &str,
    ) -> Result<Value, String> {
        let vt = unsafe { var.Anonymous.Anonymous.vt };
        if (vt & VT_ARRAY) != 0 {
            let psa = unsafe { var.Anonymous.Anonymous.Anonymous.parray };
            if psa.is_null() {
                return Ok(Value::Array(Vec::new()));
            }
            let dim = unsafe { SafeArrayGetDim(psa) };
            if dim != 1 {
                return Ok(Value::String(format!("<SAFEARRAY dim={dim}>")));
            }
            let mut lb: i32 = 0;
            let mut ub: i32 = -1;
            let hr1 = unsafe { SafeArrayGetLBound(psa, 1, &mut lb) };
            let hr2 = unsafe { SafeArrayGetUBound(psa, 1, &mut ub) };
            if hr1 < 0 || hr2 < 0 || ub < lb {
                return Ok(Value::Array(Vec::new()));
            }
            let elem_vt = vt & !VT_ARRAY;
            let mut items = Vec::with_capacity((ub - lb + 1) as usize);
            for idx in lb..=ub {
                match elem_vt {
                    VT_BSTR => {
                        let mut bstr: *mut u16 = null_mut();
                        let hr = unsafe {
                            SafeArrayGetElement(psa, &idx, &mut bstr as *mut _ as *mut c_void)
                        };
                        if hr >= 0 {
                            let s = unsafe { bstr_to_string(bstr) };
                            if !bstr.is_null() {
                                unsafe { SysFreeString(bstr) };
                            }
                            items.push(Value::String(s));
                        }
                    }
                    VT_I4 => {
                        let mut v: i32 = 0;
                        let hr = unsafe {
                            SafeArrayGetElement(psa, &idx, &mut v as *mut _ as *mut c_void)
                        };
                        if hr >= 0 {
                            items.push(Value::Int(v as i64));
                        }
                    }
                    VT_UI1 => {
                        let mut v: u8 = 0;
                        let hr = unsafe {
                            SafeArrayGetElement(psa, &idx, &mut v as *mut _ as *mut c_void)
                        };
                        if hr >= 0 {
                            items.push(Value::Int(v as i64));
                        }
                    }
                    VT_VARIANT => {
                        let mut elem = VariantGuard::empty();
                        let hr = unsafe {
                            SafeArrayGetElement(psa, &idx, &mut elem.0 as *mut _ as *mut c_void)
                        };
                        if hr >= 0 {
                            items.push(variant_to_value(&elem.0, table, next_id, label)?);
                        }
                    }
                    _ => {
                        items.push(Value::String(format!("<SAFEARRAY elem vt={elem_vt}>")));
                    }
                }
            }
            return Ok(Value::Array(items));
        }

        match vt {
            VT_EMPTY | VT_NULL => Ok(Value::Null),
            VT_BOOL => Ok(Value::Bool(
                unsafe { var.Anonymous.Anonymous.Anonymous.boolVal } != VARIANT_FALSE,
            )),
            VT_I2 => Ok(Value::Int(
                unsafe { var.Anonymous.Anonymous.Anonymous.iVal } as i64,
            )),
            VT_I4 => Ok(Value::Int(
                unsafe { var.Anonymous.Anonymous.Anonymous.lVal } as i64,
            )),
            VT_I8 => Ok(Value::Int(unsafe {
                var.Anonymous.Anonymous.Anonymous.llVal
            })),
            VT_UI1 => Ok(Value::Int(
                unsafe { var.Anonymous.Anonymous.Anonymous.bVal } as i64,
            )),
            VT_UI2 => Ok(Value::Int(
                unsafe { var.Anonymous.Anonymous.Anonymous.uiVal } as i64,
            )),
            VT_UI4 => Ok(Value::Int(
                unsafe { var.Anonymous.Anonymous.Anonymous.ulVal } as i64,
            )),
            VT_UI8 => Ok(Value::Int(
                unsafe { var.Anonymous.Anonymous.Anonymous.ullVal } as i64,
            )),
            VT_R4 => Ok(Value::Float(
                unsafe { var.Anonymous.Anonymous.Anonymous.fltVal } as f64,
            )),
            VT_R8 => Ok(Value::Float(unsafe {
                var.Anonymous.Anonymous.Anonymous.dblVal
            })),
            VT_BSTR => Ok(Value::String(unsafe {
                bstr_to_string(var.Anonymous.Anonymous.Anonymous.bstrVal)
            })),
            VT_DISPATCH => {
                let raw = unsafe { var.Anonymous.Anonymous.Anonymous.pdispVal };
                if raw.is_null() {
                    return Ok(Value::Null);
                }
                let ptr = ComPtr(raw);
                unsafe { ptr.add_ref() };
                let id = *next_id;
                *next_id += 1;
                table.insert(
                    id,
                    ComEntry {
                        prog_id: label.to_string(),
                        disp: ptr,
                    },
                );
                Ok(Value::String(format!("com:{id}")))
            }
            VT_UNKNOWN => {
                let raw = unsafe { var.Anonymous.Anonymous.Anonymous.punkVal };
                if raw.is_null() {
                    return Ok(Value::Null);
                }
                // Try QI to IDispatch without stealing ownership of var's ref
                let vtbl = unsafe { *(raw as *const *const IUnknownVtbl) };
                let mut disp_raw: *mut c_void = null_mut();
                let hr = unsafe { ((*vtbl).query_interface)(raw, &IID_IDISPATCH, &mut disp_raw) };
                if hr >= 0 && !disp_raw.is_null() {
                    let id = *next_id;
                    *next_id += 1;
                    table.insert(
                        id,
                        ComEntry {
                            prog_id: label.to_string(),
                            disp: ComPtr(disp_raw),
                        },
                    );
                    Ok(Value::String(format!("com:{id}")))
                } else {
                    Ok(Value::String(format!("<IUnknown:{raw:?}>")))
                }
            }
            other => Ok(Value::String(format!("<VARIANT vt={other}>"))),
        }
    }

    fn disp_invoke(
        disp: &ComPtr,
        dispid: i32,
        flags: u16,
        args: &[Value],
        table: &BTreeMap<u64, ComEntry>,
        ctx: &str,
    ) -> Result<VariantGuard, String> {
        // COM DISPPARAMS expects arguments in reverse order.
        let mut guards = Vec::with_capacity(args.len());
        for arg in args.iter().rev() {
            guards.push(value_to_variant(arg, table)?);
        }
        let mut raw_args: Vec<VARIANT> = guards.iter().map(|g| g.0).collect();

        let mut dispid_put = DISPID_PROPERTYPUT;
        let is_put = (flags & DISPATCH_PROPERTYPUT) != 0;
        let params = DISPPARAMS {
            rgvarg: if raw_args.is_empty() {
                null_mut()
            } else {
                raw_args.as_mut_ptr()
            },
            rgdispidNamedArgs: if is_put { &mut dispid_put } else { null_mut() },
            cArgs: raw_args.len() as u32,
            cNamedArgs: if is_put { 1 } else { 0 },
        };

        let mut result = VariantGuard::empty();
        let mut excep: EXCEPINFO = unsafe { zeroed() };
        let mut arg_err: u32 = 0;

        let vtbl = unsafe { *(disp.0 as *const *const IDispatchVtbl) };
        let hr = unsafe {
            ((*vtbl).invoke)(
                disp.0,
                dispid,
                &GUID_NULL,
                LOCALE_USER_DEFAULT,
                flags,
                &params,
                if is_put { null_mut() } else { &mut result.0 },
                &mut excep,
                &mut arg_err,
            )
        };
        if hr < 0 {
            if let Some(detail) = extract_excepinfo(&mut excep) {
                return Err(format!("{ctx}: {detail} (HRESULT 0x{:08X})", hr as u32));
            }
            return Err(fmt_hr(ctx, hr));
        }
        let _ = extract_excepinfo(&mut excep);
        Ok(result)
    }

    fn create_dispatch(prog_id: &str) -> Result<ComPtr, String> {
        let w = to_wide(prog_id);
        let mut clsid: GUID = unsafe { zeroed() };
        let hr = unsafe { CLSIDFromProgID(w.as_ptr(), &mut clsid) };
        if hr < 0 {
            return Err(fmt_hr(&format!("CLSIDFromProgID('{prog_id}')"), hr));
        }
        let mut raw: *mut c_void = null_mut();
        let hr = unsafe {
            CoCreateInstance(&clsid, null_mut(), CLSCTX_ALL, &IID_IDISPATCH, &mut raw)
        };
        if hr < 0 || raw.is_null() {
            return Err(fmt_hr(&format!("CoCreateInstance('{prog_id}')"), hr));
        }
        Ok(ComPtr(raw))
    }

    fn enum_collection_variants(collection: &ComPtr) -> Result<Vec<VariantGuard>, String> {
        let empty = BTreeMap::new();
        let enum_var = disp_invoke(
            collection,
            DISPID_NEWENUM,
            DISPATCH_PROPERTYGET | DISPATCH_METHOD,
            &[],
            &empty,
            "IEnumVARIANT(_NewEnum)",
        )?;
        let vt = unsafe { enum_var.0.Anonymous.Anonymous.vt };
        let raw_unk = match vt {
            VT_UNKNOWN => unsafe { enum_var.0.Anonymous.Anonymous.Anonymous.punkVal },
            VT_DISPATCH => unsafe { enum_var.0.Anonymous.Anonymous.Anonymous.pdispVal },
            _ => return Err(format!("_NewEnum did not return an object (vt={vt})")),
        };
        if raw_unk.is_null() {
            return Ok(Vec::new());
        }
        let unk = ComPtr(raw_unk);
        unsafe { unk.add_ref() };
        let enumerator = unsafe { unk.query_interface(&IID_IENUMVARIANT) }
            .map_err(|hr| fmt_hr("QueryInterface(IEnumVARIANT)", hr))?;

        let vtbl = unsafe { *(enumerator.0 as *const *const IEnumVariantVtbl) };
        let mut items = Vec::new();
        loop {
            let mut item = VariantGuard::empty();
            let mut fetched: u32 = 0;
            let hr = unsafe { ((*vtbl).next)(enumerator.0, 1, &mut item.0, &mut fetched) };
            if hr == S_OK && fetched == 1 {
                items.push(item);
            } else if hr == S_FALSE || fetched == 0 {
                break;
            } else {
                return Err(fmt_hr("IEnumVARIANT::Next", hr));
            }
        }
        Ok(items)
    }

    fn value_to_json(val: &Value) -> String {
        match val {
            Value::Null => "null".to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Int(n) => n.to_string(),
            Value::Float(f) => {
                if f.is_finite() {
                    f.to_string()
                } else {
                    "null".to_string()
                }
            }
            Value::String(s) => json_escape(s),
            Value::Array(items) => {
                let inner: Vec<String> = items.iter().map(value_to_json).collect();
                format!("[{}]", inner.join(","))
            }
        }
    }

    fn run_wmi_query(
        wql: &str,
        namespace: &str,
        table: &mut BTreeMap<u64, ComEntry>,
        next_id: &mut u64,
    ) -> Result<Value, String> {
        let locator = create_dispatch("WbemScripting.SWbemLocator")?;
        let connect_id = disp_get_id(&locator, "ConnectServer")?;
        let svc_var = disp_invoke(
            &locator,
            connect_id,
            DISPATCH_METHOD,
            &[
                Value::String(".".to_string()),
                Value::String(namespace.to_string()),
            ],
            table,
            "SWbemLocator.ConnectServer",
        )?;
        let svc_raw = unsafe { svc_var.0.Anonymous.Anonymous.Anonymous.pdispVal };
        if unsafe { svc_var.0.Anonymous.Anonymous.vt } != VT_DISPATCH || svc_raw.is_null() {
            return Err("SWbemLocator.ConnectServer did not return SWbemServices".to_string());
        }
        let services = ComPtr(svc_raw);
        unsafe { services.add_ref() };

        let exec_id = disp_get_id(&services, "ExecQuery")?;
        let set_var = disp_invoke(
            &services,
            exec_id,
            DISPATCH_METHOD,
            &[Value::String(wql.to_string())],
            table,
            "SWbemServices.ExecQuery",
        )?;
        let set_raw = unsafe { set_var.0.Anonymous.Anonymous.Anonymous.pdispVal };
        if unsafe { set_var.0.Anonymous.Anonymous.vt } != VT_DISPATCH || set_raw.is_null() {
            return Err("SWbemServices.ExecQuery did not return SWbemObjectSet".to_string());
        }
        let obj_set = ComPtr(set_raw);
        unsafe { obj_set.add_ref() };

        let objects = enum_collection_variants(&obj_set)?;
        let mut rows = Vec::with_capacity(objects.len());

        for obj_var in objects {
            if unsafe { obj_var.0.Anonymous.Anonymous.vt } != VT_DISPATCH {
                continue;
            }
            let obj_raw = unsafe { obj_var.0.Anonymous.Anonymous.Anonymous.pdispVal };
            if obj_raw.is_null() {
                continue;
            }
            let obj = ComPtr(obj_raw);
            unsafe { obj.add_ref() };

            let props_id = disp_get_id(&obj, "Properties_")?;
            let props_var = disp_invoke(
                &obj,
                props_id,
                DISPATCH_PROPERTYGET,
                &[],
                table,
                "SWbemObject.Properties_",
            )?;
            let props_raw = unsafe { props_var.0.Anonymous.Anonymous.Anonymous.pdispVal };
            if unsafe { props_var.0.Anonymous.Anonymous.vt } != VT_DISPATCH || props_raw.is_null() {
                continue;
            }
            let props_col = ComPtr(props_raw);
            unsafe { props_col.add_ref() };

            let props = enum_collection_variants(&props_col)?;
            let mut fields = Vec::with_capacity(props.len());
            for prop_var in props {
                if unsafe { prop_var.0.Anonymous.Anonymous.vt } != VT_DISPATCH {
                    continue;
                }
                let prop_raw = unsafe { prop_var.0.Anonymous.Anonymous.Anonymous.pdispVal };
                if prop_raw.is_null() {
                    continue;
                }
                let prop = ComPtr(prop_raw);
                unsafe { prop.add_ref() };

                let name_id = disp_get_id(&prop, "Name")?;
                let name_var =
                    disp_invoke(&prop, name_id, DISPATCH_PROPERTYGET, &[], table, "SWbemProperty.Name")?;
                let name = match variant_to_value(&name_var.0, table, next_id, "wmi.prop")? {
                    Value::String(s) => s,
                    other => other.to_string(),
                };

                let val_id = disp_get_id(&prop, "Value")?;
                let val_var = disp_invoke(
                    &prop,
                    val_id,
                    DISPATCH_PROPERTYGET,
                    &[],
                    table,
                    "SWbemProperty.Value",
                )?;
                let val = variant_to_value(&val_var.0, table, next_id, "wmi.val")?;
                fields.push(format!("{}:{}", json_escape(&name), value_to_json(&val)));
            }
            rows.push(Value::String(format!("{{{}}}", fields.join(","))));
        }

        Ok(Value::Array(rows))
    }

    struct ComEntry {
        prog_id: String,
        disp: ComPtr,
    }

    enum ComCommand {
        Create {
            prog_id: String,
        },
        Get {
            handle_id: u64,
            prop: String,
        },
        Set {
            handle_id: u64,
            prop: String,
            value: Value,
        },
        Call {
            handle_id: u64,
            method: String,
            args: Vec<Value>,
        },
        Release {
            handle_id: u64,
        },
        List,
        WmiQuery {
            wql: String,
            namespace: String,
        },
    }

    struct ComRequest {
        cmd: ComCommand,
        reply: mpsc::Sender<Result<Value, String>>,
    }

    fn com_worker() -> &'static mpsc::Sender<ComRequest> {
        static TX: OnceLock<mpsc::Sender<ComRequest>> = OnceLock::new();
        TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<ComRequest>();
            thread::Builder::new()
                .name("muton-com-sta".to_string())
                .spawn(move || {
                    let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
                    let initialized = hr >= 0;
                    let mut table: BTreeMap<u64, ComEntry> = BTreeMap::new();
                    let mut next_id: u64 = 1;

                    while let Ok(req) = rx.recv() {
                        let res = if !initialized {
                            Err(fmt_hr("CoInitializeEx(COINIT_APARTMENTTHREADED)", hr))
                        } else {
                            handle_command(req.cmd, &mut table, &mut next_id)
                        };
                        let _ = req.reply.send(res);
                    }

                    table.clear();
                    if initialized {
                        unsafe { CoUninitialize() };
                    }
                })
                .expect("failed to spawn COM STA worker thread");
            tx
        })
    }

    fn handle_command(
        cmd: ComCommand,
        table: &mut BTreeMap<u64, ComEntry>,
        next_id: &mut u64,
    ) -> Result<Value, String> {
        match cmd {
            ComCommand::Create { prog_id } => {
                let disp = create_dispatch(&prog_id)?;
                let id = *next_id;
                *next_id += 1;
                table.insert(id, ComEntry { prog_id, disp });
                Ok(Value::String(format!("com:{id}")))
            }
            ComCommand::Get { handle_id, prop } => {
                let entry = table
                    .get(&handle_id)
                    .ok_or_else(|| format!("unknown COM handle 'com:{handle_id}'"))?;
                let dispid = disp_get_id(&entry.disp, &prop)?;
                let res = disp_invoke(
                    &entry.disp,
                    dispid,
                    DISPATCH_PROPERTYGET,
                    &[],
                    table,
                    &format!("com_get({prop})"),
                )?;
                let label = format!("{}.{prop}", entry.prog_id);
                variant_to_value(&res.0, table, next_id, &label)
            }
            ComCommand::Set {
                handle_id,
                prop,
                value,
            } => {
                let entry = table
                    .get(&handle_id)
                    .ok_or_else(|| format!("unknown COM handle 'com:{handle_id}'"))?;
                let dispid = disp_get_id(&entry.disp, &prop)?;
                let _ = disp_invoke(
                    &entry.disp,
                    dispid,
                    DISPATCH_PROPERTYPUT,
                    &[value],
                    table,
                    &format!("com_set({prop})"),
                )?;
                Ok(Value::Bool(true))
            }
            ComCommand::Call {
                handle_id,
                method,
                args,
            } => {
                let entry = table
                    .get(&handle_id)
                    .ok_or_else(|| format!("unknown COM handle 'com:{handle_id}'"))?;
                let dispid = disp_get_id(&entry.disp, &method)?;
                let res = disp_invoke(
                    &entry.disp,
                    dispid,
                    DISPATCH_METHOD | DISPATCH_PROPERTYGET,
                    &args,
                    table,
                    &format!("com_call({method})"),
                )?;
                let label = format!("{}.{method}()", entry.prog_id);
                variant_to_value(&res.0, table, next_id, &label)
            }
            ComCommand::Release { handle_id } => {
                if table.remove(&handle_id).is_some() {
                    Ok(Value::Bool(true))
                } else {
                    Err(format!("unknown COM handle 'com:{handle_id}'"))
                }
            }
            ComCommand::List => {
                let items = table
                    .iter()
                    .map(|(id, entry)| {
                        Value::String(format!(
                            "{{\"handle\":\"com:{id}\",\"prog_id\":{}}}",
                            json_escape(&entry.prog_id)
                        ))
                    })
                    .collect();
                Ok(Value::Array(items))
            }
            ComCommand::WmiQuery { wql, namespace } => {
                run_wmi_query(&wql, &namespace, table, next_id)
            }
        }
    }

    fn send_cmd(cmd: ComCommand) -> Result<Value, String> {
        let (reply_tx, reply_rx) = mpsc::channel();
        com_worker()
            .send(ComRequest {
                cmd,
                reply: reply_tx,
            })
            .map_err(|_| "COM STA worker thread is not running".to_string())?;
        reply_rx
            .recv()
            .map_err(|_| "COM STA worker thread closed unexpectedly".to_string())?
    }

    pub fn com_create(prog_id: &str) -> Result<Value, String> {
        send_cmd(ComCommand::Create {
            prog_id: prog_id.to_string(),
        })
    }

    pub fn com_get(handle_id: u64, prop: &str) -> Result<Value, String> {
        send_cmd(ComCommand::Get {
            handle_id,
            prop: prop.to_string(),
        })
    }

    pub fn com_set(handle_id: u64, prop: &str, value: Value) -> Result<Value, String> {
        send_cmd(ComCommand::Set {
            handle_id,
            prop: prop.to_string(),
            value,
        })
    }

    pub fn com_call(handle_id: u64, method: &str, args: Vec<Value>) -> Result<Value, String> {
        send_cmd(ComCommand::Call {
            handle_id,
            method: method.to_string(),
            args,
        })
    }

    pub fn com_release(handle_id: u64) -> Result<Value, String> {
        send_cmd(ComCommand::Release { handle_id })
    }

    pub fn com_list() -> Result<Value, String> {
        send_cmd(ComCommand::List)
    }

    pub fn wmi_query(wql: &str, namespace: Option<&str>) -> Result<Value, String> {
        send_cmd(ComCommand::WmiQuery {
            wql: wql.to_string(),
            namespace: namespace.unwrap_or(r"root\cimv2").to_string(),
        })
    }
}

#[cfg(not(windows))]
mod imp {
    use mutonse::value::Value;

    fn unsupported(op: &str) -> Result<Value, String> {
        Err(format!(
            "muton-plugin-os-windows: '{op}' is only supported on Windows"
        ))
    }

    pub fn com_create(_prog_id: &str) -> Result<Value, String> {
        unsupported("com_create")
    }
    pub fn com_get(_handle_id: u64, _prop: &str) -> Result<Value, String> {
        unsupported("com_get")
    }
    pub fn com_set(_handle_id: u64, _prop: &str, _value: Value) -> Result<Value, String> {
        unsupported("com_set")
    }
    pub fn com_call(_handle_id: u64, _method: &str, _args: Vec<Value>) -> Result<Value, String> {
        unsupported("com_call")
    }
    pub fn com_release(_handle_id: u64) -> Result<Value, String> {
        unsupported("com_release")
    }
    pub fn com_list() -> Result<Value, String> {
        unsupported("com_list")
    }
    pub fn wmi_query(_wql: &str, _namespace: Option<&str>) -> Result<Value, String> {
        unsupported("wmi_query")
    }
}

pub use imp::{com_call, com_create, com_get, com_list, com_release, com_set, wmi_query};

/// Parse a COM handle ID from either `"com:<id>"` or integer `<id>`.
pub fn parse_handle_id(fn_name: &str, val: Option<&Value>, idx: usize) -> Result<u64, String> {
    match val {
        Some(Value::String(s)) => {
            let num = s.strip_prefix("com:").unwrap_or(s.as_str());
            num.parse::<u64>().map_err(|_| {
                format!("{fn_name}: argument {} must be a COM handle (e.g. \"com:1\"), got '{s}'", idx + 1)
            })
        }
        Some(Value::Int(n)) if *n > 0 => Ok(*n as u64),
        Some(other) => Err(format!(
            "{fn_name}: argument {} must be a COM handle (\"com:<id>\" or positive int), got {other:?}",
            idx + 1
        )),
        None => Err(format!("{fn_name}: missing argument {} (handle)", idx + 1)),
    }
}
