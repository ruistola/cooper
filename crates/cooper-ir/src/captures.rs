//! Captures by value: the captured variables a closure can hold copies of.
//!
//! A closure captures a variable by reference: its environment points to the variable,
//! which then lives as long as the closure does, on the heap if the closure may outlive
//! the frame. A variable that nothing writes after its declaration holds one value for its
//! whole life, so its closures can hold copies of that value instead, and the variable can
//! stay in the frame.
//!
//! Writing a variable is assigning it or part of its own storage (a field, a static array's
//! element), growing it (an array's `push`), or taking its address (`&x`, `&x[i]` of a static
//! array, a pointer-receiver method), after which a write through the pointer cannot be ruled
//! out. A write in a closure is a write of the variable it captures, and a variable captured
//! by reference stays so in the closures its closures make, which share it.

use std::collections::{HashMap, HashSet};

use cooper_frontend::types::Type;

use crate::escape::key;
use crate::{visit_exprs_mut, Function, Intrinsic, IrExpr, IrExprKind};

/// Per function (by [`key`]), the variables, its own or captured from its environment, that
/// closures hold copies of. Names are as [`rename::distinguish`](crate::rename::distinguish)
/// makes them.
pub(crate) fn by_value(functions: &[Function]) -> HashMap<String, HashSet<String>> {
    let pointer_receivers: HashSet<String> = functions
        .iter()
        .filter(|f| matches!(f.receiver.as_ref().map(|r| &r.ty), Some(Type::Pointer(_))))
        .map(|f| key(&f.item, &f.type_args))
        .collect();
    let env: HashMap<String, Vec<String>> = functions
        .iter()
        .filter_map(|f| Some((key(&f.item, &f.type_args), f.env.as_ref()?.iter().map(|p| p.name.clone()).collect())))
        .collect();
    let mut written: HashMap<String, HashSet<String>> = HashMap::new();
    let mut captured: HashMap<String, HashSet<String>> = HashMap::new();
    // Each closure made: its maker, the lifted functions that take its environment, and what it captures.
    let mut sites: Vec<(String, Vec<String>, Vec<String>)> = Vec::new();
    for function in functions {
        let maker = key(&function.item, &function.type_args);
        let writes = written.entry(maker.clone()).or_default();
        let captures = captured.entry(maker.clone()).or_default();
        captures.extend(env.get(&maker).into_iter().flatten().cloned());
        // The IR has only a mutable visitor.
        visit_exprs_mut(&mut function.body.to_vec(), &mut |expr| match &expr.kind {
            IrExprKind::Assign { target, .. } => assigned(target, writes),
            IrExprKind::AddressOf(place) => writes.extend(root(place)),
            IrExprKind::Intrinsic { op, args } => {
                let static_array = matches!(args.first().map(|a| &a.ty), Some(Type::StaticArray(..)));
                let writes_own = match op {
                    Intrinsic::ArrayPush | Intrinsic::ArrayReserve | Intrinsic::ArrayPushString => true,
                    Intrinsic::ArraySet | Intrinsic::ArrayElementPtr | Intrinsic::ArraySlice { .. } => static_array,
                    _ => false,
                };
                if writes_own {
                    writes.extend(root(&args[0]));
                }
            }
            IrExprKind::Method { receiver, item, type_args } => {
                if pointer_receivers.contains(&key(item, type_args)) && !matches!(receiver.ty, Type::Pointer(_)) {
                    writes.extend(root(receiver));
                }
            }
            IrExprKind::Closure { item, type_args, captures: names } => {
                captures.extend(names.iter().cloned());
                let lifted = Some(key(item, type_args)).filter(|k| env.contains_key(k));
                sites.push((maker.clone(), lifted.into_iter().collect(), names.clone()));
            }
            IrExprKind::GenericClosure { item, captures: names } => {
                captures.extend(names.iter().cloned());
                // Every instance of a generic nested function shares the environment.
                let instances = functions.iter().filter(|f| f.item == *item && f.env.is_some()).map(|f| key(&f.item, &f.type_args));
                sites.push((maker.clone(), instances.collect(), names.clone()));
            }
            _ => {}
        });
    }
    // A closure's write of what it captures writes the captured variable, and one captured by
    // reference is by reference in the closures it is captured by in turn.
    let mut by_reference = written;
    loop {
        let mut changed = false;
        for (maker, closures, names) in &sites {
            for closure in closures {
                for (name, inner) in names.iter().zip(&env[closure]) {
                    if by_reference[closure].contains(inner) {
                        changed |= by_reference.get_mut(maker).expect("every function is listed").insert(name.clone());
                    }
                    if by_reference[maker].contains(name) {
                        changed |= by_reference.get_mut(closure).expect("every function is listed").insert(inner.clone());
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    captured
        .into_iter()
        .map(|(function, names)| {
            let by_value = names.difference(&by_reference[&function]).cloned().collect();
            (function, by_value)
        })
        .collect()
}

/// Record the variables an assignment to `target` writes.
fn assigned(target: &IrExpr, writes: &mut HashSet<String>) {
    if let IrExprKind::Tuple(targets) = &target.kind {
        targets.iter().for_each(|t| assigned(t, writes));
    } else {
        writes.extend(root(target));
    }
}

/// The variable whose own storage a place expression is, if it is one: a variable, a field of
/// one, or an element of a static array in one.
pub(crate) fn root(place: &IrExpr) -> Option<String> {
    match &place.kind {
        IrExprKind::Var(name) => Some(name.clone()),
        IrExprKind::Field { target, .. } if !matches!(target.ty, Type::Pointer(_)) => root(target),
        IrExprKind::Intrinsic { op: Intrinsic::ArrayGet, args } if matches!(args[0].ty, Type::StaticArray(..)) => {
            root(&args[0])
        }
        _ => None,
    }
}
