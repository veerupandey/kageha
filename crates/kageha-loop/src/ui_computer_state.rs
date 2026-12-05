//! Verify declarative checks against a fresh, window-scoped Accessibility read.
use kageha_workflow::verification::{AxCheck, AxRegion, AxSelector, Verification};
use serde_json::{json, Value};
use std::{collections::BTreeMap, io};

pub(crate) fn requirement(args: &Value) -> io::Result<Verification> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Supply the exact pid and window_id and 1–16 distinct Accessibility assertions",
        )
    };
    let mut fields = args.as_object().cloned().ok_or_else(invalid)?;
    if fields
        .insert("type".into(), json!("computer_state"))
        .is_some()
    {
        return Err(invalid());
    }
    let proof: Verification =
        serde_json::from_value(Value::Object(fields)).map_err(|_| invalid())?;
    if !proof.valid() {
        return Err(invalid());
    }
    Ok(proof)
}

type Rows<'a> = BTreeMap<u64, &'a Value>;

fn index(rows: &[Value]) -> Option<Rows<'_>> {
    let mut indexed = BTreeMap::new();
    let mut roots = 0;
    for row in rows {
        let id = row["element_index"].as_u64()?;
        if let Some(parent) = row.get("parent_index") {
            if !indexed.contains_key(&parent.as_u64()?) {
                return None;
            }
        } else {
            roots += 1;
        }
        if indexed.insert(id, row).is_some() {
            return None;
        }
    }
    (roots == 1).then_some(indexed)
}

fn ancestors<'a>(rows: &'a Rows<'a>, row: &'a Value) -> impl Iterator<Item = &'a Value> {
    let parent = |node: &'a Value| rows.get(&node["parent_index"].as_u64()?).copied();
    std::iter::successors(parent(row), move |row| parent(row))
}

fn matches_selector(row: &Value, selector: &AxSelector) -> bool {
    row["role"] == selector.role
        && selector
            .label
            .as_deref()
            .is_none_or(|label| row["label"] == label)
}

fn in_region(rows: &Rows<'_>, row: &Value, region: Option<AxRegion>) -> bool {
    region.is_none_or(|region| {
        let web = row["role"] == "AXWebArea"
            || ancestors(rows, row).any(|parent| parent["role"] == "AXWebArea");
        web == (region == AxRegion::WebContent)
    })
}

fn check(rows: &Rows<'_>, assertion: &AxCheck) -> Value {
    // A named container must identify one scope even when a duplicate contains
    // none of the requested controls. An unnamed ancestor just narrows the role.
    if let Some(within) = assertion
        .within
        .as_ref()
        .filter(|selector| selector.label.is_some())
    {
        let count = rows
            .values()
            .filter(|row| matches_selector(row, within) && in_region(rows, row, assertion.region))
            .take(2)
            .count();
        if count != 1 {
            return json!({"passed":false,"reason":"The named ancestor is absent or ambiguous."});
        }
    }
    let mut matches = rows.values().copied().filter(|row| {
        matches_selector(row, &assertion.element)
            && in_region(rows, row, assertion.region)
            && assertion.within.as_ref().is_none_or(|within| {
                ancestors(rows, row).any(|parent| {
                    matches_selector(parent, within) && in_region(rows, parent, assertion.region)
                })
            })
    });
    let Some(row) = matches.next().filter(|_| matches.next().is_none()) else {
        return json!({"passed":false,"reason":"The element is absent or ambiguous in the requested scope."});
    };
    if assertion
        .value
        .as_ref()
        .is_some_and(|value| &row["value"] != value)
    {
        return json!({"passed":false,"reason":"The observed element value differs."});
    }
    if assertion
        .enabled
        .is_some_and(|enabled| row["enabled"] != enabled)
    {
        return json!({"passed":false,"reason":"The observed enabled state differs."});
    }
    json!({"passed":true})
}

pub(crate) fn verify(inspection: &Value, proof: &Verification) -> Value {
    let Verification::ComputerState {
        pid,
        window_id,
        assertions,
    } = proof
    else {
        return json!({"passed":false});
    };
    let result = &inspection["result"];
    let complete = inspection["status"] == "ok"
        && inspection["read_only"] == true
        && result["ok"] == true
        && result["pid"] == *pid
        && result["window_id"] == *window_id
        && result["is_diff"] == false
        && result["condensed"] == false
        && result["elements_complete"] == true;
    let rows = result["elements"]
        .as_array()
        .and_then(|elements| index(elements));
    let Some(rows) = rows.filter(|_| complete) else {
        return json!({"passed":false,"reason":"The exact window's full Accessibility tree could not be verified."});
    };
    let checks: Vec<_> = assertions
        .iter()
        .map(|assertion| check(&rows, assertion))
        .collect();
    json!({"passed":checks.iter().all(|check| check["passed"] == true),"checks":checks})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assertions_bind_to_exact_window_and_separate_browser_chrome_from_web_content() {
        let proof = requirement(&json!({"pid":7,"window_id":8,"assertions":[
            {"region":"application","element":{"role":"AXTextField","label":"Location"},
                "within":{"role":"AXToolbar"},"value":"example.test/forms/123"},
            {"region":"web_content","element":{"role":"AXRadioButton","label":"report.pdf"},
                "within":{"role":"AXGroup","label":"Form review"},"value":1,"enabled":true}
        ]}))
        .unwrap();
        let original = json!({"status":"ok","read_only":true,"result":{
            "ok":true,"pid":7,"window_id":8,"is_diff":false,"condensed":false,"elements_complete":true,
            "elements":[
                {"element_index":0,"role":"AXWindow"},
                {"element_index":1,"parent_index":0,"role":"AXToolbar"},
                {"element_index":2,"parent_index":1,"role":"AXTextField","label":"Location","value":"example.test/forms/123"},
                {"element_index":3,"parent_index":0,"role":"AXWebArea"},
                {"element_index":4,"parent_index":3,"role":"AXGroup","label":"Form review"},
                {"element_index":5,"parent_index":4,"role":"AXRadioButton","label":"report.pdf","value":1,"enabled":true},
                {"element_index":6,"parent_index":3,"role":"AXToolbar"},
                {"element_index":7,"parent_index":6,"role":"AXTextField","label":"Location","value":"example.test/forms/123"}
            ]
        }});
        assert_eq!(verify(&original, &proof)["passed"], true);

        for (path, value) in [
            ("/read_only", json!(false)),
            ("/result/elements/2/value", json!("example.test/forms/124")),
            ("/result/elements/2/parent_index", json!(999)),
            ("/result/elements/5/parent_index", json!(3)),
            ("/result/elements/5/value", json!(0)),
            ("/result/elements/5/enabled", json!(false)),
            ("/result/window_id", json!(9)),
            ("/result/elements_complete", json!(false)),
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert_eq!(verify(&changed, &proof)["passed"], false, "{path}");
        }
        let mut ambiguous = original;
        ambiguous["result"]["elements"]
            .as_array_mut()
            .unwrap()
            .push(
                json!({"element_index":8,"parent_index":3,"role":"AXGroup","label":"Form review"}),
            );
        assert_eq!(verify(&ambiguous, &proof)["passed"], false);
    }
}
