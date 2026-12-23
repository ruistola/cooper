//! Strings, arrays, and the runtime intrinsics.

use super::*;

impl Emitter<'_, '_> {
    /// The data pointer and length of a string value.
    pub(super) fn string_parts(&mut self, string: &Value) -> (String, String) {
        let data = self.assign(&format!("extractvalue {STRING} {}, 0", string.operand));
        let len = self.assign(&format!("extractvalue {STRING} {}, 1", string.operand));
        (data, len)
    }

    /// A fresh string holding `left` followed by `right`.
    pub(super) fn concat(&mut self, left: &Value, right: &Value, span: Span) -> Result<Value, CodegenError> {
        self.module.declare(CONCAT_DECL);
        let (a, a_len) = self.string_parts(left);
        let (b, b_len) = self.string_parts(right);
        let out = self.slot(None, &Type::Primitive("string".to_string()), span)?;
        let local = self.local_flag(Storage::Built(span));
        self.inst(&format!(
            "call void @cooper_string_concat(ptr {a}, i64 {a_len}, ptr {b}, i64 {b_len}, ptr {}, i32 {local})",
            out.ptr
        ));
        Ok(self.load(&out).expect("a string has a value"))
    }

    /// `s.length()`, `s.byteAt(i)`, `s.charAt(i)`, and `s[lo..hi]` on a string: its size in
    /// bytes, the byte or char at an offset, and the byte range as a string sharing the
    /// original's storage.
    fn string_intrinsic(&mut self, op: Intrinsic, args: &[IrExpr], span: Span) -> Result<Value, CodegenError> {
        let string = self.expr(&args[0])?.expect("a string has a value");
        let (data, length) = self.string_parts(&string);
        let Intrinsic::StringSlice { inclusive } = op else {
            if op == Intrinsic::StringData {
                return Ok(Value { ty: "ptr".to_string(), operand: data });
            }
            if matches!(op, Intrinsic::StringByteAt | Intrinsic::StringCharAt) {
                let index = self.expr(&args[1])?.expect("an index has a value");
                let index = self.widen_index(&index, &args[1].ty);
                let outside = self.assign(&format!("icmp uge i64 {index}, {length}"));
                self.panic_if(&outside, "index out of bounds", span);
                let slot = self.assign(&format!("getelementptr i8, ptr {data}, i64 {index}"));
                let operand = self.assign(&format!("load i8, ptr {slot}"));
                if op == Intrinsic::StringByteAt {
                    return Ok(Value { ty: "i8".to_string(), operand });
                }
                let high = self.assign(&format!("and i8 {operand}, -64"));
                let inside = self.assign(&format!("icmp eq i8 {high}, -128"));
                self.panic_if(&inside, "string offset is not on a char boundary", span);
                let width = self.stack_alloc("i32");
                self.module.declare("declare i32 @cooper_decode_char(ptr, i64, i64, ptr)");
                let operand = self.assign(&format!(
                    "call i32 @cooper_decode_char(ptr {data}, i64 {length}, i64 {index}, ptr {width})"
                ));
                return Ok(Value { ty: "i32".to_string(), operand });
            }
            return Ok(Value { ty: "i64".to_string(), operand: length });
        };
        let start = self.expr(&args[1])?.expect("a bound has a value");
        let start = self.widen_index(&start, &args[1].ty);
        let end = match args.get(2) {
            Some(end_expr) => {
                let end = self.expr(end_expr)?.expect("a bound has a value");
                let end = self.widen_index(&end, &end_expr.ty);
                if inclusive { self.assign(&format!("add i64 {end}, 1")) } else { end }
            }
            None => length.clone(),
        };
        let past_end = self.assign(&format!("icmp ugt i64 {end}, {length}"));
        self.panic_if(&past_end, "slice bounds out of range", span);
        let reversed = self.assign(&format!("icmp ugt i64 {start}, {end}"));
        self.panic_if(&reversed, "slice bounds out of range", span);
        // A string stays valid UTF-8, so both ends must start a char (or be the end).
        self.module.declare("declare i32 @cooper_char_boundary(ptr, i64, i64)");
        for offset in [&start, &end] {
            let on = self.assign(&format!("call i32 @cooper_char_boundary(ptr {data}, i64 {length}, i64 {offset})"));
            let off = self.assign(&format!("icmp eq i32 {on}, 0"));
            self.panic_if(&off, "slice offset is not on a char boundary", span);
        }
        let count = self.assign(&format!("sub i64 {end}, {start}"));
        let first = self.assign(&format!("getelementptr i8, ptr {data}, i64 {start}"));
        let fields = vec![
            Some(Value { ty: "ptr".to_string(), operand: first }),
            Some(Value { ty: "i64".to_string(), operand: count }),
        ];
        Ok(self.aggregate(STRING, fields))
    }

    /// An array operand as the `{ ptr, length, capacity }` value array operations work on.
    /// A static array is viewed in place, or in a temporary when it is not stored anywhere;
    /// `writes` says the view is to be written through, which a nil place discards.
    pub(super) fn array_view(&mut self, array: &IrExpr, writes: bool) -> Result<Value, CodegenError> {
        let Type::StaticArray(_, len) = &array.ty else {
            return Ok(self.expr(array)?.expect("an array has a value"));
        };
        let ptr = match self.place(array)? {
            Some(place) => self.access_ptr(&place, if writes { "@cooper.sink" } else { "@cooper.zero" }),
            None if !writes && is_constant_literal(array) => {
                let values = self.values(array)?;
                let llvm = self.value_type(&array.ty, array.span)?.expect("an array has an LLVM type");
                let elements = values.iter().map(|v| format!("{} {}", v.ty, v.operand)).collect::<Vec<_>>();
                self.module.constant(&llvm, &format!("[{}]", elements.join(", ")))
            }
            None => {
                let value = self.expr(array)?;
                let slot = self.slot(None, &array.ty, array.span)?;
                self.store(&slot, value.as_ref());
                slot.ptr
            }
        };
        Ok(self.array_value(ptr, len.to_string(), len.to_string()))
    }

    /// The values of an array literal's elements.
    fn values(&mut self, literal: &IrExpr) -> Result<Vec<Value>, CodegenError> {
        let IrExprKind::Intrinsic { args, .. } = &literal.kind else { unreachable!("an array literal") };
        args.iter().map(|a| Ok(self.expr(a)?.expect("an element has a value"))).collect()
    }

    /// The size in bytes of one value of LLVM type `llvm`, as an `i64` operand.
    pub(super) fn size_of(&mut self, llvm: &str) -> String {
        let end = self.assign(&format!("getelementptr {llvm}, ptr null, i32 1"));
        self.assign(&format!("ptrtoint ptr {end} to i64"))
    }

    /// A built-in array operation.
    pub(super) fn intrinsic(&mut self, op: Intrinsic, args: &[IrExpr], result: &Type, span: Span) -> Result<Option<Value>, CodegenError> {
        if op == Intrinsic::BitCast {
            let value = self.expr(&args[0])?.expect("a reinterpreted value is a number");
            let ty = Scalar::of(result).expect("a bit cast gives a number").llvm();
            let operand = self.assign(&format!("bitcast {} {} to {ty}", value.ty, value.operand));
            return Ok(Some(Value { ty, operand }));
        }
        if let Intrinsic::FloatMath(name) = op {
            let ty = Scalar::of(result).expect("a float function gives a float").llvm();
            let mut operands = Vec::new();
            for arg in args {
                let value = self.expr(arg)?.expect("a float function's argument is a float");
                operands.push(format!("{ty} {}", value.operand));
            }
            // LLVM's own intrinsics become instructions where the target has them; the rest are
            // the C library's.
            let symbol = match (name, ty.as_str()) {
                ("sqrt" | "fma" | "copysign" | "floor" | "ceil" | "round" | "roundEven" | "trunc", _) => {
                    format!("llvm.{}.{}", name.to_lowercase(), if ty == "float" { "f32" } else { "f64" })
                }
                (_, "float") => format!("{name}f"),
                _ => name.to_string(),
            };
            let params = vec![ty.as_str(); args.len()].join(", ");
            self.module.declare(&format!("declare {ty} @{symbol}({params})"));
            let operand = self.assign(&format!("call {ty} @{symbol}({})", operands.join(", ")));
            return Ok(Some(Value { ty, operand }));
        }
        if matches!(op, Intrinsic::ToCString | Intrinsic::FromCString | Intrinsic::CopyBytes) {
            return self.ffi(op, args, result, span).map(Some);
        }
        if matches!(
            op,
            Intrinsic::FormatBegin
                | Intrinsic::FormatPrint
                | Intrinsic::FormatEnter
                | Intrinsic::FormatLeave
                | Intrinsic::FormatLabel
                | Intrinsic::FormatReference
                | Intrinsic::FormatTake
                | Intrinsic::FormatView
                | Intrinsic::FormatRelease
                | Intrinsic::FormatText
                | Intrinsic::FormatQuoted
                | Intrinsic::FormatScalar
                | Intrinsic::FormatRadix(_)
                | Intrinsic::FormatFixed { .. }
                | Intrinsic::Pad { .. }
        ) {
            return self.formatting(op, args, span);
        }
        if op == Intrinsic::ArrayLiteral {
            let values = args.iter().map(|a| self.expr(a)).collect::<Result<Vec<_>, _>>()?;
            return match result {
                Type::Array(elem) => self.array_literal(elem, values, span).map(Some),
                Type::StaticArray(..) => {
                    let llvm = self.value_type(result, span)?.expect("an array has an LLVM type");
                    Ok(Some(self.aggregate(&llvm, values)))
                }
                _ => unreachable!("an array literal is an array"),
            };
        }
        if op == Intrinsic::Spawn {
            let thread = self.expr(&args[0])?.expect("a function value has a value");
            let code = self.assign(&format!("extractvalue {FUNC_VALUE} {}, 0", thread.operand));
            let env = self.assign(&format!("extractvalue {FUNC_VALUE} {}, 1", thread.operand));
            self.module.declare("declare i64 @cooper_spawn(ptr, ptr)");
            let id = self.assign(&format!("call i64 @cooper_spawn(ptr {code}, ptr {env})"));
            return Ok(Some(Value { operand: id, ty: "i64".to_string() }));
        }
        if op == Intrinsic::SourceLocation {
            let text = self.module.locate(&self.file, span);
            let bytes = self.module.string(&text);
            return Ok(Some(Value {
                ty: STRING.to_string(),
                operand: format!("{{ ptr {bytes}, i64 {} }}", text.len()),
            }));
        }
        if matches!(op, Intrinsic::StringLength | Intrinsic::StringByteAt | Intrinsic::StringCharAt | Intrinsic::StringData | Intrinsic::StringSlice { .. }) {
            return self.string_intrinsic(op, args, span).map(Some);
        }
        let (Type::Array(elem) | Type::StaticArray(elem, _)) = &args[0].ty else {
            unreachable!("an array intrinsic's first argument is the array");
        };
        let elem = (**elem).clone();
        if matches!(op, Intrinsic::ArrayPush | Intrinsic::ArrayReserve | Intrinsic::ArrayPushString) {
            return self.grow_in_place(op, args, &elem, span);
        }
        let writes = matches!(op, Intrinsic::ArraySet | Intrinsic::ArrayElementPtr);
        let array = self.array_view(&args[0], writes)?;
        match op {
            Intrinsic::ArrayLiteral
            | Intrinsic::ToCString
            | Intrinsic::FromCString
            | Intrinsic::CopyBytes
            | Intrinsic::FormatBegin
            | Intrinsic::FormatPrint
            | Intrinsic::FormatEnter
            | Intrinsic::FormatLeave
            | Intrinsic::FormatLabel
            | Intrinsic::FormatReference
            | Intrinsic::FormatTake
            | Intrinsic::FormatView
            | Intrinsic::FormatRelease
            | Intrinsic::FormatText
            | Intrinsic::FormatQuoted
            | Intrinsic::FormatScalar
            | Intrinsic::FormatRadix(_)
            | Intrinsic::FormatFixed { .. }
            | Intrinsic::Pad { .. }
            | Intrinsic::StringLength
            | Intrinsic::StringByteAt
            | Intrinsic::StringCharAt
            | Intrinsic::StringData
            | Intrinsic::BitCast
            | Intrinsic::FloatMath(_)
            | Intrinsic::SourceLocation
            | Intrinsic::Spawn
            | Intrinsic::StringSlice { .. } => unreachable!("handled above"),
            Intrinsic::Format(_) | Intrinsic::Interpolate | Intrinsic::Limit { .. } => unreachable!("expanded before code generation"),
            Intrinsic::ArrayLength => {
                let operand = self.assign(&format!("extractvalue {ARRAY} {}, 1", array.operand));
                Ok(Some(Value {
                    ty: "i64".to_string(),
                    operand,
                }))
            }
            Intrinsic::ArrayGet | Intrinsic::ArraySet | Intrinsic::ArrayElementPtr => {
                let index = self.expr(&args[1])?.expect("an index has a value");
                let ptr = self.element(&array, &index, &args[1].ty, &elem, span)?;
                let place = Place {
                    ptr: ptr.clone(),
                    llvm: self.value_type(&elem, span)?,
                    ty: elem,
                    nullable: false,
                    local: false,
                };
                match op {
                    Intrinsic::ArrayGet => Ok(self.load(&place)),
                    Intrinsic::ArraySet => {
                        let value = self.expr(&args[2])?;
                        self.store(&place, value.as_ref());
                        Ok(None)
                    }
                    _ => Ok(Some(Value {
                        ty: "ptr".to_string(),
                        operand: ptr,
                    })),
                }
            }
            Intrinsic::ArrayPush | Intrinsic::ArrayReserve | Intrinsic::ArrayPushString => unreachable!("handled above"),
            Intrinsic::ArraySlice { inclusive } => {
                let start = self.expr(&args[1])?.expect("a bound has a value");
                let start = self.widen_index(&start, &args[1].ty);
                let end = match args.get(2) {
                    Some(end_expr) => {
                        let end = self.expr(end_expr)?.expect("a bound has a value");
                        let end = self.widen_index(&end, &end_expr.ty);
                        Some(if inclusive { self.assign(&format!("add i64 {end}, 1")) } else { end })
                    }
                    None => None,
                };
                self.slice(&array, &elem, &start, end, span).map(Some)
            }
            Intrinsic::ArrayCopy => self.copy(&array, &elem, span).map(Some),
            Intrinsic::ArrayUtf8 => {
                let data = self.assign(&format!("extractvalue {ARRAY} {}, 0", array.operand));
                let length = self.assign(&format!("extractvalue {ARRAY} {}, 1", array.operand));
                self.module.declare("declare i32 @cooper_utf8_valid(ptr, i64)");
                self.module.declare(COPY_BYTES_DECL);
                let valid = self.assign(&format!("call i32 @cooper_utf8_valid(ptr {data}, i64 {length})"));
                let valid = self.assign(&format!("icmp ne i32 {valid}, 0"));
                let local = self.local_flag(Storage::Built(span));
                let copy = self.assign(&format!("call ptr @cooper_copy_bytes(ptr {data}, i64 {length}, i32 {local})"));
                let fields = vec![
                    Some(Value { ty: "ptr".to_string(), operand: copy }),
                    Some(Value { ty: "i64".to_string(), operand: length }),
                ];
                let text = self.aggregate(STRING, fields);
                let some = self.construct(result, "Some", vec![Some(text)], span)?;
                let none = self.construct(result, "None", Vec::new(), span)?;
                let operand = self.assign(&format!("select i1 {valid}, {} {}, {} {}", some.ty, some.operand, none.ty, none.operand));
                Ok(Some(Value { ty: some.ty, operand }))
            }
        }
    }

    /// `push`, `reserve`, and `pushString`, which change the array at the receiver's place (a temporary's,
    /// if the receiver is no place). The argument is evaluated after the place and before
    /// the array is read, so an argument that changes the same array is seen.
    fn grow_in_place(&mut self, op: Intrinsic, args: &[IrExpr], elem: &Type, span: Span) -> Result<Option<Value>, CodegenError> {
        let place = match self.place(&args[0])? {
            Some(place) => place,
            None => {
                let value = self.expr(&args[0])?;
                let temp = self.slot(None, &args[0].ty, span)?;
                self.store(&temp, value.as_ref());
                temp
            }
        };
        let arg = self.expr(&args[1])?;
        let array = self.load(&place).expect("an array has a value");
        let a = &array.operand;
        let data = self.assign(&format!("extractvalue {ARRAY} {a}, 0"));
        let length = self.assign(&format!("extractvalue {ARRAY} {a}, 1"));
        let capacity = self.assign(&format!("extractvalue {ARRAY} {a}, 2"));
        let Some(llvm) = self.value_type(elem, span)? else {
            // Unit elements occupy no storage: only a push changes anything, the length.
            if op == Intrinsic::ArrayPush {
                let longer = self.assign(&format!("add i64 {length}, 1"));
                let grown = self.array_value(data, longer.clone(), longer);
                self.store(&place, Some(&grown));
            }
            return Ok(None);
        };
        // The array is changed field by field: its data pointer, which needs a write barrier, only when the
        // storage moves, so that pushing into spare capacity writes only the length.
        let header = Place { ptr: self.access_ptr(&place, "@cooper.sink"), nullable: false, ..place };
        match op {
            Intrinsic::ArrayPush => self.push(&header, &data, &length, &capacity, &llvm, elem, arg.as_ref(), span),
            Intrinsic::ArrayReserve => {
                let count = arg.as_ref().expect("a count has a value");
                self.reserve(&header, &data, &length, &capacity, &llvm, elem, &count.operand, span);
            }
            _ => {
                let (bytes, count) = self.string_parts(arg.as_ref().expect("a string has a value"));
                self.reserve(&header, &data, &length, &capacity, &llvm, elem, &count, span);
                self.append_bytes(&header, &length, &bytes, &count);
            }
        }
        Ok(arg.filter(|_| op == Intrinsic::ArrayPush))
    }

    /// Append the `count` bytes at `bytes` to the `u8[]` at `header`, of `length` elements, which has
    /// room for them that it owns (or `count` is 0), and make the room after them its own.
    fn append_bytes(&mut self, header: &Place, length: &str, bytes: &str, count: &str) {
        let [copy, done] = ["append", "appended"].map(|label| self.fresh(label));
        let any = self.assign(&format!("icmp ne i64 {count}, 0"));
        self.terminate(&format!("br i1 {any}, label %{copy}, label %{done}"));
        self.start_block(&copy);
        let storage = self.assign(&format!("load ptr, ptr {}", header.ptr));
        let room = self.assign(&format!("getelementptr {ARRAY}, ptr {}, i32 0, i32 2", header.ptr));
        let room = self.assign(&format!("load i64, ptr {room}"));
        let slot = self.assign(&format!("getelementptr i8, ptr {storage}, i64 {length}"));
        self.module.declare("declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)");
        self.inst(&format!("call void @llvm.memcpy.p0.p0.i64(ptr {slot}, ptr {bytes}, i64 {count}, i1 false)"));
        let next = self.assign(&format!("getelementptr i8, ptr {slot}, i64 {count}"));
        let word = self.ownership_word(&storage, &room, "i8");
        let next = self.assign(&format!("ptrtoint ptr {next} to i64"));
        self.inst(&format!("store i64 {next}, ptr {word}"));
        let longer = self.assign(&format!("add i64 {length}, {count}"));
        let field = self.assign(&format!("getelementptr {ARRAY}, ptr {}, i32 0, i32 1", header.ptr));
        self.inst(&format!("store i64 {longer}, ptr {field}"));
        self.terminate(&format!("br label %{done}"));
        self.start_block(&done);
    }

    /// Point the array at `header` to `storage`, returned by `cooper_array_grow`, with room for
    /// `capacity` elements. The runtime applied the write barrier for the data pointer, which keeps
    /// the barrier's code out of every push.
    fn rehome(&mut self, header: &Place, storage: &str, capacity: &str) {
        self.inst(&format!("store ptr {storage}, ptr {}", header.ptr));
        let room = self.assign(&format!("getelementptr {ARRAY}, ptr {}, i32 0, i32 2", header.ptr));
        self.inst(&format!("store i64 {capacity}, ptr {room}"));
    }

    /// A `std.ffi` copy between Cooper and C data, of result type `result`.
    fn ffi(&mut self, op: Intrinsic, args: &[IrExpr], result: &Type, span: Span) -> Result<Value, CodegenError> {
        let arg = self.expr(&args[0])?.expect("an ffi argument has a value");
        match op {
            Intrinsic::ToCString => {
                let (data, length) = self.string_parts(&arg);
                self.module.declare(TO_CSTRING_DECL);
                let c = self.assign(&format!("call ptr @cooper_to_cstring(ptr {data}, i64 {length})"));
                let llvm = self.value_type(result, span)?.expect("a CString has a value");
                let pointer = Value {
                    ty: "ptr".to_string(),
                    operand: c,
                };
                Ok(self.aggregate(&llvm, vec![Some(pointer)]))
            }
            Intrinsic::FromCString => {
                let c = self.assign(&format!("extractvalue {} {}, 0", arg.ty, arg.operand));
                self.module.declare(FROM_CSTRING_DECL);
                let out = self.slot(None, result, span)?;
                self.inst(&format!("call void @cooper_from_cstring(ptr {c}, ptr {})", out.ptr));
                Ok(self.load(&out).expect("a string has a value"))
            }
            Intrinsic::CopyBytes => {
                let count = self.expr(&args[1])?.expect("a count has a value");
                let negative = self.assign(&format!("icmp slt i64 {}, 0", count.operand));
                self.panic_if(&negative, "negative byte count", span);
                self.module.declare(COPY_BYTES_DECL);
                let local = self.local_flag(Storage::Built(span));
                let data = self.assign(&format!(
                    "call ptr @cooper_copy_bytes(ptr {}, i64 {}, i32 {local})",
                    arg.operand, count.operand
                ));
                let word = |operand: &str| Some(Value {
                    ty: "i64".to_string(),
                    operand: operand.to_string(),
                });
                let fields = vec![
                    Some(Value {
                        ty: "ptr".to_string(),
                        operand: data,
                    }),
                    word(&count.operand),
                    word(&count.operand),
                ];
                Ok(self.aggregate(ARRAY, fields))
            }
            _ => unreachable!("not a std.ffi intrinsic"),
        }
    }

    /// A fresh array of the given elements, its capacity exactly its length.
    fn array_literal(&mut self, elem: &Type, values: Vec<Option<Value>>, span: Span) -> Result<Value, CodegenError> {
        let count = values.len();
        if count == 0 {
            return Ok(Value {
                ty: ARRAY.to_string(),
                operand: "zeroinitializer".to_string(),
            });
        }
        let data = match self.value_type(elem, span)? {
            Some(llvm) => {
                let shape = format!("[{count} x {llvm}]");
                let desc = self.module.type_descriptor(elem);
                let storage = if self.stack_arrays.contains(&span) {
                    self.stack_alloc(&shape)
                } else {
                    self.allocate(Some(Storage::Backing(span)), &shape, desc.as_deref())
                };
                for (index, value) in values.iter().enumerate() {
                    let value = value.as_ref().expect("an element has a value");
                    let slot = self.assign(&format!("getelementptr {llvm}, ptr {storage}, i64 {index}"));
                    self.inst(&format!("store {llvm} {}, ptr {slot}", value.operand));
                }
                storage
            }
            None => "null".to_string(),
        };
        let pointer = Value {
            ty: "ptr".to_string(),
            operand: data,
        };
        let length = Value {
            ty: "i64".to_string(),
            operand: count.to_string(),
        };
        Ok(self.aggregate(ARRAY, vec![Some(pointer), Some(length.clone()), Some(length)]))
    }

    /// The address of element `index` (of integer type `index_ty`) of `array`, stopping
    /// the program when the index is out of bounds.
    pub(super) fn element(
        &mut self,
        array: &Value,
        index: &Value,
        index_ty: &Type,
        elem: &Type,
        span: Span,
    ) -> Result<String, CodegenError> {
        let index = self.widen_index(index, index_ty);
        let length = self.assign(&format!("extractvalue {ARRAY} {}, 1", array.operand));
        // Compared unsigned, a negative index is a huge one: one test rejects both.
        let outside = self.assign(&format!("icmp uge i64 {index}, {length}"));
        self.panic_if(&outside, "index out of bounds", span);
        let data = self.assign(&format!("extractvalue {ARRAY} {}, 0", array.operand));
        Ok(match self.value_type(elem, span)? {
            Some(llvm) => self.assign(&format!("getelementptr {llvm}, ptr {data}, i64 {index}")),
            None => data,
        })
    }

    /// An integer of type `ty` (an index, or a number to format) as an `i64` operand,
    /// extended by its signedness.
    pub(super) fn widen_index(&mut self, index: &Value, ty: &Type) -> String {
        match Scalar::of(ty) {
            Some(Scalar::Int { bits: 64, .. }) => index.operand.clone(),
            Some(Scalar::Int { signed: true, .. }) => {
                self.assign(&format!("sext {} {} to i64", index.ty, index.operand))
            }
            Some(Scalar::Int { signed: false, .. }) => {
                self.assign(&format!("zext {} {} to i64", index.ty, index.operand))
            }
            _ => unreachable!("a checked index is an integer"),
        }
    }

    /// Elements `start` up to `end` (the array's end when `None`) of `array`, sharing
    /// its elements, with capacity equal to its length so growing the slice copies
    /// first. Bounds outside `0 <= start <= end <= length` stop the program.
    fn slice(
        &mut self,
        array: &Value,
        elem: &Type,
        start: &str,
        end: Option<String>,
        span: Span,
    ) -> Result<Value, CodegenError> {
        let a = &array.operand;
        let data = self.assign(&format!("extractvalue {ARRAY} {a}, 0"));
        let length = self.assign(&format!("extractvalue {ARRAY} {a}, 1"));
        let end = end.unwrap_or_else(|| length.clone());
        // Unsigned, a negative bound is huge: checking `end <= length` and then
        // `start <= end` rejects every bound outside the array.
        let past_end = self.assign(&format!("icmp ugt i64 {end}, {length}"));
        self.panic_if(&past_end, "slice bounds out of range", span);
        let reversed = self.assign(&format!("icmp ugt i64 {start}, {end}"));
        self.panic_if(&reversed, "slice bounds out of range", span);
        let count = self.assign(&format!("sub i64 {end}, {start}"));
        let first = match self.value_type(elem, span)? {
            Some(llvm) => self.assign(&format!("getelementptr {llvm}, ptr {data}, i64 {start}")),
            // Unit elements occupy no storage.
            None => data,
        };
        Ok(self.array_value(first, count.clone(), count))
    }

    /// `array.copy()`: a fresh array holding a copy of the elements, with capacity
    /// equal to its length.
    fn copy(&mut self, array: &Value, elem: &Type, span: Span) -> Result<Value, CodegenError> {
        let a = &array.operand;
        let data = self.assign(&format!("extractvalue {ARRAY} {a}, 0"));
        let length = self.assign(&format!("extractvalue {ARRAY} {a}, 1"));
        let storage = match self.value_type(elem, span)? {
            Some(llvm) => self.grown(&data, &length, &length, &llvm, elem, span),
            None => data,
        };
        Ok(self.array_value(storage, length.clone(), length))
    }

    /// `reserve(n)` on the array at `header`, of storage `data`, `length`, and `capacity`: unchanged
    /// when `n` more elements fit in spare capacity it owns, otherwise moved to a copy with
    /// capacity for the larger of `length + n` and twice the current capacity. A negative
    /// `n` reserves nothing.
    #[allow(clippy::too_many_arguments)]
    fn reserve(&mut self, header: &Place, data: &str, length: &str, capacity: &str, llvm: &str, elem: &Type, count: &str, span: Span) {
        let negative = self.assign(&format!("icmp slt i64 {count}, 0"));
        let wanted = self.assign(&format!("select i1 {negative}, i64 0, i64 {count}"));
        let nothing = self.assign(&format!("icmp eq i64 {wanted}, 0"));
        let sized = self.fresh("sized");
        let grow = self.fresh("reserve");
        let ready = self.fresh("reserved");
        self.terminate(&format!("br i1 {nothing}, label %{ready}, label %{sized}"));
        self.start_block(&sized);
        let spare = self.assign(&format!("sub i64 {capacity}, {length}"));
        let fits = self.assign(&format!("icmp ule i64 {wanted}, {spare}"));
        self.owned_room(data, length, capacity, llvm, &fits, &grow, &ready);
        self.start_block(&grow);
        let needed = self.assign(&format!("add i64 {length}, {wanted}"));
        let doubled = self.assign(&format!("shl i64 {capacity}, 1"));
        let more = self.assign(&format!("icmp ugt i64 {needed}, {doubled}"));
        let grown_capacity = self.assign(&format!("select i1 {more}, i64 {needed}, i64 {doubled}"));
        let grown = self.grown(data, length, &grown_capacity, llvm, elem, span);
        self.rehome(header, &grown, &grown_capacity);
        self.start_block(&ready);
    }

    /// Branch to `ready` when `fits` holds and the spare capacity of storage `data` is this
    /// array's to write, which its ownership word (see `cooper_array_grow`) records: the
    /// slot it holds is the one after this array's last element. Branch to `grow` otherwise.
    /// Gives the address of that first spare slot and the block that branches to `ready`.
    #[allow(clippy::too_many_arguments)]
    fn owned_room(&mut self, data: &str, length: &str, capacity: &str, llvm: &str, fits: &str, grow: &str, ready: &str) -> (String, String) {
        let check = self.fresh("owned");
        self.terminate(&format!("br i1 {fits}, label %{check}, label %{grow}"));
        self.start_block(&check);
        let slot = self.assign(&format!("getelementptr {llvm}, ptr {data}, i64 {length}"));
        let word = self.ownership_word(data, capacity, llvm);
        let next = self.assign(&format!("load ptr, ptr {word}"));
        let owned = self.assign(&format!("icmp eq ptr {next}, {slot}"));
        self.terminate(&format!("br i1 {owned}, label %{ready}, label %{grow}"));
        (slot, check)
    }

    /// The address of the ownership word of storage `data` with room for `capacity`
    /// elements of LLVM type `llvm`: after the elements, rounded up to 8 bytes.
    fn ownership_word(&mut self, data: &str, capacity: &str, llvm: &str) -> String {
        let size = self.size_of(llvm);
        let bytes = self.assign(&format!("mul i64 {capacity}, {size}"));
        let padded = self.assign(&format!("add i64 {bytes}, 7"));
        let offset = self.assign(&format!("and i64 {padded}, -8"));
        self.assign(&format!("getelementptr i8, ptr {data}, i64 {offset}"))
    }

    /// Fresh storage for `capacity` elements of LLVM type `llvm`, holding a copy of the
    /// `length` elements at `data`, built by the operation at `span`.
    fn grown(&mut self, data: &str, length: &str, capacity: &str, llvm: &str, elem: &Type, span: Span) -> String {
        self.module.declare(GROW_DECL);
        let size = self.size_of(llvm);
        let desc = self.module.type_descriptor(elem);
        let local = self.local_flag(Storage::Built(span));
        self.assign(&format!(
            "call ptr @cooper_array_grow(ptr {data}, i64 {length}, i64 {capacity}, i64 {size}, ptr {}, i32 {local})",
            desc.as_deref().unwrap_or("null")
        ))
    }

    /// An array value from its storage, length, and capacity operands.
    pub(super) fn array_value(&mut self, storage: String, length: String, capacity: String) -> Value {
        let fields = [("ptr", storage), ("i64", length), ("i64", capacity)]
            .into_iter()
            .map(|(ty, operand)| Some(Value { ty: ty.to_string(), operand }))
            .collect();
        self.aggregate(ARRAY, fields)
    }

    /// `push(value)` on the array at `header`, of storage `data`, `length`, and `capacity`:
    /// `value` appended. Spare capacity the array owns is written in place; otherwise the array
    /// first moves to a copy of its elements in fresh storage of twice the length (at least four).
    #[allow(clippy::too_many_arguments)]
    fn push(&mut self, header: &Place, data: &str, length: &str, capacity: &str, llvm: &str, elem: &Type, value: Option<&Value>, span: Span) {
        let grow = self.fresh("grow");
        let ready = self.fresh("ready");
        let fits = self.assign(&format!("icmp ult i64 {length}, {capacity}"));
        let (slot, owned) = self.owned_room(data, length, capacity, llvm, &fits, &grow, &ready);
        self.start_block(&grow);
        let empty = self.assign(&format!("icmp eq i64 {length}, 0"));
        let doubled = self.assign(&format!("shl i64 {length}, 1"));
        let grown_capacity = self.assign(&format!("select i1 {empty}, i64 4, i64 {doubled}"));
        let grown = self.grown(data, length, &grown_capacity, llvm, elem, span);
        self.rehome(header, &grown, &grown_capacity);
        let grown_slot = self.assign(&format!("getelementptr {llvm}, ptr {grown}, i64 {length}"));
        let grown_from = self.current.clone();
        self.start_block(&ready);
        let storage = self.assign(&format!("phi ptr [ {data}, %{owned} ], [ {grown}, %{grown_from} ]"));
        let room = self.assign(&format!("phi i64 [ {capacity}, %{owned} ], [ {grown_capacity}, %{grown_from} ]"));
        let slot = self.assign(&format!("phi ptr [ {slot}, %{owned} ], [ {grown_slot}, %{grown_from} ]"));
        if let Some(value) = value {
            self.write_barrier(&slot, elem, value);
            self.inst(&format!("store {llvm} {}, ptr {slot}", value.operand));
        }
        let next = self.assign(&format!("getelementptr {llvm}, ptr {slot}, i64 1"));
        let word = self.ownership_word(&storage, &room, llvm);
        // The word points into the same storage, so storing it never hides an object from the collector.
        let next = self.assign(&format!("ptrtoint ptr {next} to i64"));
        self.inst(&format!("store i64 {next}, ptr {word}"));
        let longer = self.assign(&format!("add i64 {length}, 1"));
        let count = self.assign(&format!("getelementptr {ARRAY}, ptr {}, i32 0, i32 1", header.ptr));
        self.inst(&format!("store i64 {longer}, ptr {count}"));
    }

    /// Frame storage for one value of LLVM type `llvm`, reserved in the entry block.
    pub(super) fn stack_alloc(&mut self, llvm: &str) -> String {
        let ptr = self.fresh("%s");
        writeln!(self.allocas, "  {ptr} = alloca {llvm}").expect("writing to a String cannot fail");
        ptr
    }

    /// Storage for one value of LLVM type `llvm` of the allocation `storage`, where the escape analysis
    /// places it: on the heap, on the local stack, or on the local stack only when the caller passed
    /// `%local`. `desc` is as for [`heap_alloc`](Self::heap_alloc).
    pub(super) fn allocate(&mut self, storage: Option<Storage>, llvm: &str, desc: Option<&str>) -> String {
        match storage.and_then(|s| self.placements.get(&s).copied()) {
            None => self.heap_alloc(llvm, desc),
            Some(Placement::Local) => self.local_alloc(llvm, desc),
            Some(Placement::Result) => {
                let given = self.assign("icmp ne i32 %local, 0");
                let [on_stack, on_heap, join] = ["onlocal", "onheap", "allocated"].map(|label| self.fresh(label));
                self.terminate(&format!("br i1 {given}, label %{on_stack}, label %{on_heap}"));
                self.start_block(&on_stack);
                let local = self.local_alloc(llvm, desc);
                let from_local = self.current.clone();
                self.terminate(&format!("br label %{join}"));
                self.start_block(&on_heap);
                let heap = self.heap_alloc(llvm, desc);
                let from_heap = self.current.clone();
                self.start_block(&join);
                self.assign(&format!("phi ptr [ {local}, %{from_local} ], [ {heap}, %{from_heap} ]"))
            }
        }
    }

    /// The `local` argument of a runtime function that builds the storage `storage`: whether it goes on
    /// the local stack.
    pub(super) fn local_flag(&self, storage: Storage) -> &'static str {
        match self.placements.get(&storage) {
            None => "0",
            Some(Placement::Local) => "1",
            Some(Placement::Result) => "%local",
        }
    }

    /// The running thread's local stack header (see `LocalStack` in `sched.c`): its reservation is aligned
    /// to its size, `cooper_stack_mask + 1`, and the header is the top 16 bytes of it.
    pub(super) fn local_header(&mut self) -> String {
        if let Some(header) = &self.local_header {
            return header.clone();
        }
        self.module.declare("@cooper_stack_mask = external global i64");
        self.module.declare("declare ptr @llvm.frameaddress.p0(i32)");
        self.allocas.push_str(
            "  %local.frame = call ptr @llvm.frameaddress.p0(i32 0)
               %local.address = ptrtoint ptr %local.frame to i64
               %local.mask = load i64, ptr @cooper_stack_mask
               %local.end = or i64 %local.address, %local.mask
               %local.at = sub i64 %local.end, 15
               %local.header = inttoptr i64 %local.at to ptr
",
        );
        self.local_header = Some("%local.header".to_string());
        "%local.header".to_string()
    }

    /// Storage on the local stack for one value of LLVM type `llvm`, zeroed if it can hold pointers (`desc`
    /// is set), bumped from the header's `top` while it fits below its `limit`.
    fn local_alloc(&mut self, llvm: &str, desc: Option<&str>) -> String {
        let header = self.local_header();
        let size = self.size_of(llvm);
        let padded = self.assign(&format!("add i64 {size}, 15"));
        let rounded = self.assign(&format!("and i64 {padded}, -16"));
        let top = self.assign(&format!("load ptr, ptr {header}"));
        let limit_at = self.assign(&format!("getelementptr i8, ptr {header}, i64 8"));
        let limit = self.assign(&format!("load ptr, ptr {limit_at}"));
        let [top_int, limit_int] = [&top, &limit].map(|p| self.assign(&format!("ptrtoint ptr {p} to i64")));
        let room = self.assign(&format!("sub i64 {limit_int}, {top_int}"));
        let fits = self.assign(&format!("icmp ule i64 {rounded}, {room}"));
        let [bump, slow, join] = ["bump", "localslow", "localed"].map(|label| self.fresh(label));
        self.terminate(&format!("br i1 {fits}, label %{bump}, label %{slow}"));
        self.start_block(&bump);
        let next = self.assign(&format!("getelementptr i8, ptr {top}, i64 {rounded}"));
        self.inst(&format!("store ptr {next}, ptr {header}"));
        if desc.is_some() {
            self.module.declare("declare void @llvm.memset.p0.i64(ptr, i8, i64, i1)");
            self.inst(&format!("call void @llvm.memset.p0.i64(ptr {top}, i8 0, i64 {size}, i1 false)"));
        }
        let from_bump = self.current.clone();
        self.terminate(&format!("br label %{join}"));
        self.start_block(&slow);
        self.module.declare("declare ptr @cooper_local_alloc(i64, ptr)");
        let slow_ptr = self.assign(&format!("call ptr @cooper_local_alloc(i64 {size}, ptr {})", desc.unwrap_or("null")));
        let from_slow = self.current.clone();
        self.start_block(&join);
        self.assign(&format!("phi ptr [ {top}, %{from_bump} ], [ {slow_ptr}, %{from_slow} ]"))
    }

    /// The local stack's `top`, as a mark to free what is allocated after it.
    pub(super) fn local_mark(&mut self) -> String {
        let header = self.local_header();
        self.assign(&format!("load ptr, ptr {header}"))
    }

    /// Free what was allocated on the local stack since `mark`.
    pub(super) fn local_release(&mut self, mark: &str) {
        let header = self.local_header();
        self.inst(&format!("store ptr {mark}, ptr {header}"));
    }

    /// Before a return: free what the function put on the local stack, unless its caller passed `%local`.
    pub(super) fn leave_region(&mut self) {
        let Some(mark) = self.region.clone() else { return };
        let mark = if self.local_results {
            let top = self.local_mark();
            let given = self.assign("icmp ne i32 %local, 0");
            self.assign(&format!("select i1 {given}, ptr {top}, ptr {mark}"))
        } else {
            mark
        };
        self.local_release(&mark);
    }

    /// A zeroed heap allocation for one value of LLVM type `llvm`.
    ///
    /// `desc` is the garbage collector's descriptor of one value of the type allocated, or
    /// `None` when it holds no pointers (see `gc`). Storage of several values is allocated as
    /// their array type with the descriptor of one.
    pub(super) fn heap_alloc(&mut self, llvm: &str, desc: Option<&str>) -> String {
        self.module.declare(ALLOC_DECL);
        let size = self.size_of(llvm);
        self.assign(&format!("call ptr @cooper_alloc(i64 {size}, ptr {})", desc.unwrap_or("null")))
    }
}

/// Whether `array` is a static array literal of numbers, chars, `bool`s, and strings written out, as a
/// constant's value is: read without being written, it is read from a constant global
/// instead of being built in the frame at each use.
fn is_constant_literal(array: &IrExpr) -> bool {
    let IrExprKind::Intrinsic { op: Intrinsic::ArrayLiteral, args } = &array.kind else { return false };
    let literal = |e: &IrExpr| {
        matches!(e.kind, IrExprKind::Int(_) | IrExprKind::Float(_) | IrExprKind::Bool(_) | IrExprKind::Str(_))
    };
    args.iter().all(|e| match &e.kind {
        IrExprKind::Unary { op: UnaryOp::Neg, operand } => literal(operand),
        _ => literal(e),
    })
}
