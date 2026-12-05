//! Search, select and read back one option from an observed editable combobox.
use super::*;

const EDITABLE_COMBOBOX: &str = r#"function(query) {
    return this instanceof HTMLInputElement && this.isConnected && this.ownerDocument === document
        && this.getAttribute('role') === 'combobox' && ['text','search'].includes(this.type)
        && !!(this.getAttribute('aria-controls') || this.getAttribute('aria-owns'))
        && !this.readOnly && !this.closest(':disabled,[aria-disabled=true],[aria-readonly=true],[inert]')
        && this.checkVisibility({opacityProperty:true,visibilityProperty:true})
        && (this.maxLength < 0 || this.maxLength >= query.length);
}"#;

const OPTIONS: &str = r#"function(label, scroll) {
    const normalize = text => text?.trim().replace(/\s+/g, ' ').toLowerCase();
    const lookup = id => {
        const nodes = this.getRootNode().querySelectorAll('#' + CSS.escape(id));
        return nodes.length === 1 ? nodes[0] : null;
    };
    const visible = el => el.checkVisibility({opacityProperty:true,visibilityProperty:true})
        && el.getClientRects().length > 0 && !el.closest('[aria-hidden=true],[inert]');
    const labelOf = el => normalize(el.getAttribute('aria-label') ||
        el.getAttribute('aria-labelledby')?.split(/\s+/).map(id => lookup(id)?.textContent).filter(Boolean).join(' ') ||
        el.innerText);
    if (!this.isConnected || this.ownerDocument !== document) return null;
    const roots = [...new Set([this.getAttribute('aria-controls'), this.getAttribute('aria-owns')]
        .filter(Boolean).join(' ').trim().split(/\s+/).filter(Boolean).map(lookup)
        .filter(el => el?.matches('[role=listbox]') && visible(el)))];
    const results = roots.length === 1
        ? [...roots[0].querySelectorAll('[role=option]')].filter(el => el.closest('[role=listbox]') === roots[0] && visible(el))
        : [];
    const labels = results.map(labelOf);
    const options = results.filter((el, i) => labels[i] === normalize(label));
    const result = {query:this.value, focused:this.getRootNode().activeElement === this,
        expanded:this.getAttribute('aria-expanded') === 'true',
        busy:roots.some(root => root.matches('[aria-busy=true]')), labels,
        count:options.length};
    if (options.length !== 1) return result;
    const option = options[0];
    result.disabled = !!option.closest(':disabled,[aria-disabled=true],[inert]');
    result.active = !!option.id && this.getAttribute('aria-activedescendant') === option.id;
    if (result.disabled || !result.expanded) return result;
    if (scroll) option.scrollIntoView({block:'nearest',inline:'nearest',behavior:'instant'});
    const rect = option.getBoundingClientRect();
    const x = (Math.max(0,rect.left) + Math.min(innerWidth,rect.right))/2;
    const y = (Math.max(0,rect.top) + Math.min(innerHeight,rect.bottom))/2;
    let hit = document.elementFromPoint(x,y);
    while (hit?.shadowRoot) {
        const inner = hit.shadowRoot.elementFromPoint(x,y);
        if (!inner || inner === hit) break;
        hit = inner;
    }
    if (hit && option.contains(hit)) result.point = [x,y];
    return result;
}"#;

// Resolve the display from the original control, outside of its popup. An
// explicit selector can narrow the association but cannot supply it.
const COMMIT_DISPLAY: &str = r#"function(selector, expected) {
    if (!this.isConnected || this.ownerDocument !== document || !this.matches('input[role=combobox]')) return null;
    const root = this.getRootNode();
    const unique = css => {
        const all = root.querySelectorAll(css);
        return all.length === 1 ? all[0] : null;
    };
    const tokens = attr => (this.getAttribute(attr) || '').trim().split(/\s+/).filter(Boolean);
    const described = tokens('aria-describedby').filter(id => ![...root.querySelectorAll('input[role=combobox][aria-describedby]')]
        .some(control => control !== this && control.getAttribute('aria-describedby').split(/\s+/).includes(id)))
        .map(id => unique('#' + CSS.escape(id)))
        .filter(el => el?.matches('output,[role=status]'));
    const byControl = el => this.id && unique('#' + CSS.escape(this.id)) === this
        && el.htmlFor.length === 1 && el.htmlFor.contains(this.id);
    const outputs = [...root.querySelectorAll('output[for]')].filter(byControl);
    const choices = [...new Set([...outputs,...described])].filter(el => el.id
        && unique('#' + CSS.escape(el.id)) === el && !el.closest('[role=listbox],[role=option]'));
    const node = selector ? choices.find(el => unique(selector) === el) : choices.length === 1 ? choices[0] : null;
    if (!node) return null;
    return {selector:'#' + CSS.escape(node.id), direct:outputs.includes(node),
        committed:this.getAttribute('aria-expanded') === 'false'
        && node.checkVisibility({opacityProperty:true,visibilityProperty:true})
        && !node.closest('[aria-hidden=true],[inert]') && node.innerText.trim() === expected};
}"#;

async fn commit_display(cdp: &mut Cdp, page: &Page, object: &str, selector: Option<&str>, text: &str) -> Result<Value> {
    page.check_document(cdp).await?;
    let reply = cdp.call(Some(&page.session), "Runtime.callFunctionOn", json!({
        "objectId":object, "functionDeclaration":COMMIT_DISPLAY, "returnByValue":true,
        "arguments":[{"value":selector},{"value":text}],
    })).await?;
    Ok(reply["result"]["value"].clone())
}

// Some searchable widgets replace the query with a sibling chip. Limit the
// read to a small field wrapper with exactly one combobox and ignore popup
// text. The calling action compares the display before and after selection.
async fn widget_display(cdp: &mut Cdp, page: &Page, object: &str, label: &str) -> Result<Value> {
    page.check_document(cdp).await?;
    let reply = cdp.call(Some(&page.session), "Runtime.callFunctionOn", json!({
        "objectId":object,"returnByValue":true,"arguments":[{"value":label}],
        "functionDeclaration":r#"function(label) {
            if (!this.isConnected || this.ownerDocument !== document || !this.matches('input[role=combobox]')) return null;
            const root = this.getRootNode();
            for (let scope = this.parentElement, depth = 0; scope && depth < 3; scope = scope.parentElement, depth++) {
                if (scope.matches('body,html,form,[role=form]')) break;
                if (scope.querySelectorAll('input:not([type=hidden]),textarea,select').length !== 1) break;
                const nodes = scope.querySelectorAll('*');
                if (nodes.length > 80) break;
                const matches = [...nodes].filter(node =>
                    !node.contains(this) && !node.closest('[role=listbox],[role=option],[aria-hidden=true],[inert]')
                    && node.checkVisibility({opacityProperty:true,visibilityProperty:true})
                    && node.innerText?.trim() === label
                    && ![...node.children].some(child => child.innerText?.trim() === label));
                if (matches.length > 1) break;
                if (matches.length === 1) {
                    const node = matches[0];
                    const selector = node.id ? '#' + CSS.escape(node.id) : null;
                    return {shown:true,collapsed:this.getAttribute('aria-expanded') === 'false',
                        selector:selector && root.querySelectorAll(selector).length === 1 ? selector : null};
                }
            }
            return {shown:false};
        }"#,
    })).await?;
    Ok(reply["result"]["value"].clone())
}

pub(super) async fn committed(cdp: &mut Cdp, page: &Page, expected: &Expected) -> Result<bool> {
    let backend = expected.selection_control.ok_or("combobox_commit_evidence_unassociated")?;
    let object = page.object(cdp, backend).await?;
    if expected.selector.is_empty() {
        // Widget-only evidence. The caller must have a durable dispatch
        // acknowledgement before using this readback on a pending receipt.
        page.check_document(cdp).await?;
        return page.test_object(cdp, &object, r#"function(label) {
            return this.isConnected && this.ownerDocument === document
                && this.matches('input[role=combobox][aria-expanded=false]')
                && this.value.trim() === label
                && this.checkVisibility({opacityProperty:true,visibilityProperty:true});
        }"#, json!([{"value":expected.text}])).await;
    }
    Ok(commit_display(cdp, page, &object, Some(&expected.selector), &expected.text).await?["committed"] == true)
}

fn widget_query<'a>(query: &'a str, label: &'a str) -> Option<&'a str> {
    if !same_option_text(query, label) {
        return Some(query);
    }
    query.split_once(',').map(|(prefix, _)| prefix.trim_end()).filter(|prefix| prefix.chars().count() >= 3)
        .or_else(|| shorter_query(query, label)).or_else(|| {
        let (end, _) = query.char_indices().next_back()?;
        let prefix = query[..end].trim_end();
        (!prefix.is_empty()).then_some(prefix)
    })
}

fn same_option_text(left: &str, right: &str) -> bool {
    let normalize = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    normalize(left) == normalize(right)
}

async fn options(
    cdp: &mut Cdp,
    page: &Page,
    object: &str,
    label: &str,
    scroll: bool,
) -> Result<Value> {
    page.check_document(cdp).await?;
    let reply = cdp
        .call(
            Some(&page.session),
            "Runtime.callFunctionOn",
            json!({
                "objectId":object, "functionDeclaration":OPTIONS, "returnByValue":true,
                "arguments":[{"value":label},{"value":scroll}],
            }),
        )
        .await?;
    let value = reply["result"]["value"].clone();
    if !value.is_object() {
        return Err("combobox_control_changed");
    }
    Ok(value)
}

async fn press(cdp: &mut Cdp, page: &Page, name: &str) -> Result<()> {
    let key = Key::parse(name)?;
    page.check_document(cdp).await?;
    key.send(cdp, &page.tab_session, true).await?;
    key.send(cdp, &page.tab_session, false).await
}

async fn blocked(
    cdp: &mut Cdp,
    page: &Page,
    journal: &mut ActionJournal<'_>,
    receipt: &Receipt,
    code: &str,
) -> Result<Value> {
    let receipt = journal
        .finish(
            &receipt.workspace_id,
            &receipt.request_id,
            ReceiptState::Reconciled,
        )
        .await?;
    page.detach(cdp).await?;
    Ok(
        json!({"status":"blocked","error_code":code,"receipt":receipt,"input_sent":true,"selection_sent":false}),
    )
}

fn qualified_option_prefix(label: &str) -> Option<&str> {
    label
        .split_once(" · ")
        .or_else(|| label.split_once(" — "))
        .map(|(prefix, _)| prefix.trim())
}

fn shorter_query<'a>(query: &'a str, label: &str) -> Option<&'a str> {
    qualified_option_prefix(query)
        .or_else(|| {
            // The search text can omit the separator visible in the exact option label.
            let prefix = qualified_option_prefix(label)?;
            let (start, rest) = query.split_at_checked(prefix.len())?;
            (start.eq_ignore_ascii_case(prefix) && rest.starts_with(char::is_whitespace))
                .then_some(start)
        })
        .or_else(|| query.split_once(" of ").map(|(_, suffix)| suffix))
        .or_else(|| query.rsplit_once(' ').map(|(prefix, _)| prefix))
        .map(str::trim).filter(|text| text.chars().count() >= 3 && text.len() < query.len())
}

async fn focus_for_search(cdp: &mut Cdp, page: &Page, object: &str) -> Result<bool> {
    page.test_object(cdp, object, r#"function() {
        this.focus(); this.select();
        return this.getRootNode().activeElement === this;
    }"#, json!([])).await
}

async fn wait_options(cdp: &mut Cdp, page: &Page, object: &str, label: &str, query: &str,
    before: &Value, deadline: Instant, retry_missing: bool) -> Result<Value> {
    let mut previous = Value::Null;
    let mut saw_busy = false;
    loop {
        let current = options(cdp, page, object, label, false).await?;
        if current["focused"] != true || current["query"] != query { return Err("combobox_search_changed"); }
        // A completed async query can return exactly the previous labels.
        saw_busy |= current["busy"] == true;
        let fresh = before["query"] == query || current["labels"] != before["labels"] || saw_busy;
        if fresh && current["busy"] != true && current["expanded"] == true
            && current["count"] == 1 && current["disabled"] != true && current["labels"] == previous {
            return Ok(current["labels"].clone());
        }
        // The widget reported that this search finished. Give the one shorter
        // search the rest of the original deadline when no exact match appeared.
        if retry_missing && saw_busy && current["busy"] != true && current["expanded"] == true
            && current["count"] == 0 && current["labels"] == previous {
            return Err("combobox_option_missing");
        }
        if Instant::now() >= deadline {
            return Err(if !fresh { "combobox_results_stale" }
                else if current["count"].as_u64().unwrap_or(0) > 1 { "combobox_option_ambiguous" }
                else if current["disabled"] == true { "combobox_option_disabled" }
                else { "combobox_option_missing" });
        }
        previous = current["labels"].clone();
        tokio::time::sleep(Duration::from_millis(65)).await;
    }
}

pub(super) async fn select(
    cdp: &mut Cdp,
    journal: &mut ActionJournal<'_>,
    request: &Request,
    page: &Page,
    object: &str,
    backend: u64,
    observed: &Value,
    browser_id: String,
    target_id: String,
    label: &str,
    search: Option<&str>,
    expected: Option<&Expected>,
    dispatched: &AtomicBool,
) -> Result<Value> {
    let mut query = search.unwrap_or(label).trim();
    if label.trim().is_empty()
        || query.is_empty()
        || query.len() > 512
        || query.chars().any(char::is_control)
        || label.chars().any(char::is_control)
        || expected.is_some_and(|e| {
            e.selector.trim().is_empty()
                || e.selector.len() > 512
                || e.text.trim().is_empty()
                || e.text.len() > 512
                || e.text.trim() != label.trim()
                || e.url.is_some()
        })
    {
        return Err("invalid_params");
    }
    if !page
        .test_object(cdp, object, EDITABLE_COMBOBOX, json!([{"value":query}]))
        .await?
    {
        return Err("combobox_not_searchable");
    }
    let display = commit_display(cdp, page, object, expected.map(|e| e.selector.as_str()), label.trim()).await?;
    let selector = display["selector"].as_str().filter(|selector| selector.len() <= 512);
    if expected.is_some() && selector.is_none() {
        return Err("combobox_commit_evidence_unassociated");
    }
    let mut committed_value = selector.map(|selector| json!({"selector":selector,"property":"text","expected":label.trim()}));
    if selector.is_none() {
        // A distinct draft query makes the post-selection change observable.
        // Matching text that the agent just typed would prove only search.
        query = widget_query(query, label.trim()).ok_or("combobox_commit_evidence_required")?;
    }
    if display["committed"] == true {
        if display["direct"] != true { return Err("combobox_commit_evidence_unassociated"); }
        page.detach(cdp).await?;
        return Ok(json!({"verification":"already_applied","committed_value":committed_value,
            "input_sent":false,"selection_sent":false}));
    }
    let expected = Expected { selector: selector.unwrap_or_default().to_owned(), text: label.trim().to_owned(), url: None,
        selection_control: Some(backend) };
    let receipt = Receipt {
        request_id: request.request_id.clone(),
        workspace_id: request.workspace_id.clone(),
        client_id: request.client_id.clone(),
        service_epoch: request.service_epoch.clone().ok_or("stale_service_epoch")?,
        browser_id,
        target_id,
        document_id: page.tab_document.clone(),
        frame_id: page.receipt_frame().0,
        frame_document_id: page.receipt_frame().1,
        result_document_id: None,
        action: Action::Select,
        expected: Some(expected.clone()),
        batch: None,
        plan: None,
        input_evidence: None,
        upload_evidence: None,
        submission_context: None,
        confirmation: None,
        resolution: None,
        confirmation_source: None,
        personal_checkout: None,
        state: ReceiptState::Dispatching,
    };
    journal.check_new(&receipt).await?;
    let before = options(cdp, page, object, label, false).await?;
    page.check_label(cdp, backend, observed).await?;
    journal.authorize(request).await?;
    let remaining = request.deadline_ms.saturating_sub(now_ms());
    if remaining < 1000 {
        return Err("input_deadline_budget_exhausted");
    }
    let deadline = Instant::now() + Duration::from_millis(remaining.saturating_sub(200).min(4000));
    if !focus_for_search(cdp, page, object).await? {
        return Err("combobox_focus_changed");
    }
    page.check_document(cdp).await?;
    journal.authorize(request).await?;
    journal.begin(receipt.clone()).await?;
    dispatched.store(true, Ordering::Relaxed);
    cdp.call(
        Some(&page.tab_session),
        "Input.insertText",
        json!({"text":query}),
    )
    .await?;

    let shorter = shorter_query(query, label).filter(|candidate| remaining >= 2400
        && journal.supports_combobox_search_retry()
        && (selector.is_some() || !same_option_text(candidate, label)));
    let first_deadline = if shorter.is_some() { deadline - Duration::from_millis(1100) } else { deadline };
    let mut found = wait_options(cdp, page, object, label, query, &before, first_deadline, shorter.is_some()).await;
    let mut search_retried = false;
    if let Some(shorter) = shorter.filter(|_| matches!(found, Err("combobox_option_missing" | "combobox_results_stale"))) {
        let reconciled = journal.finish(&receipt.workspace_id, &receipt.request_id, ReceiptState::Reconciled).await?;
        let before = options(cdp, page, object, label, false).await?;
        page.check_label(cdp, backend, observed).await?;
        if !focus_for_search(cdp, page, object).await? {
            return blocked(cdp, page, journal, &receipt, "combobox_search_changed").await;
        }
        page.check_document(cdp).await?;
        journal.retry_combobox_search(request, &reconciled)?;
        query = shorter;
        search_retried = true;
        cdp.call(Some(&page.tab_session), "Input.insertText", json!({"text":query})).await?;
        found = wait_options(cdp, page, object, label, query, &before, deadline, false).await;
    }
    let previous = match found {
        Ok(labels) => labels,
        Err(code @ ("combobox_search_changed" | "combobox_results_stale" | "combobox_option_ambiguous"
            | "combobox_option_disabled" | "combobox_option_missing")) => return blocked(cdp, page, journal, &receipt, code).await,
        Err(error) => return Err(error),
    };

    let current = options(cdp, page, object, label, true).await?;
    let ready = |v: &Value| {
        v["focused"] == true
            && v["query"] == query
            && v["expanded"] == true
            && v["count"] == 1
            && v["disabled"] != true
            && v["busy"] != true
            && v["labels"] == previous
    };
    if !ready(&current) {
        return blocked(cdp, page, journal, &receipt, "combobox_results_stale").await;
    }
    if let Some(selector) = selector {
        if commit_display(cdp, page, object, Some(selector), &expected.text).await?["selector"] != selector {
            return blocked(cdp, page, journal, &receipt, "combobox_commit_evidence_unassociated").await;
        }
    }
    let display_before = if selector.is_none() {
        widget_display(cdp, page, object, label.trim()).await?["shown"] == true
    } else {
        false
    };
    journal.authorize(request).await?;
    if let Some((x, y)) = current["point"][0]
        .as_f64()
        .zip(current["point"][1].as_f64())
        .filter(|_| page.owners.is_empty())
    {
        cdp.call(
            Some(&page.tab_session),
            "Input.dispatchMouseEvent",
            crate::panel::mouse_click("mousePressed", x, y, "left", 1, 0),
        )
        .await?;
        page.check_document(cdp).await?;
        cdp.call(
            Some(&page.tab_session),
            "Input.dispatchMouseEvent",
            crate::panel::mouse_click("mouseReleased", x, y, "left", 1, 0),
        )
        .await?;
    } else {
        let mut active = current;
        for _ in 0..24 {
            if !ready(&active) || active["active"] == true || Instant::now() >= deadline {
                break;
            }
            press(cdp, page, "ArrowDown").await?;
            active = options(cdp, page, object, label, false).await?;
        }
        if active["expanded"] != true {
            return Err("combobox_selection_unconfirmed");
        }
        if !ready(&active) || active["active"] != true {
            return blocked(
                cdp,
                page,
                journal,
                &receipt,
                "combobox_option_not_actionable",
            )
            .await;
        }
        journal.authorize(request).await?;
        press(cdp, page, "Enter").await?;
    }
    journal
        .finish(
            &receipt.workspace_id,
            &receipt.request_id,
            ReceiptState::Returned,
        )
        .await?;
    let selected = loop {
        page.check_document(cdp).await?;
        let mut applied = committed(cdp, page, &expected).await?;
        if !applied && selector.is_none() && !display_before {
            let after = widget_display(cdp, page, object, label.trim()).await?;
            applied = after["shown"] == true && after["collapsed"] == true;
            if applied {
                committed_value = after["selector"].as_str().filter(|selector| selector.len() <= 512)
                    .map(|selector| json!({"selector":selector,"property":"text","expected":label.trim()}));
            }
        }
        if applied {
            break journal
                .finish(
                    &receipt.workspace_id,
                    &receipt.request_id,
                    ReceiptState::Verified,
                )
                .await?;
        }
        if Instant::now() >= deadline {
            return Err("combobox_selection_unconfirmed");
        }
        tokio::time::sleep(Duration::from_millis(65)).await;
    };
    page.detach(cdp).await?;
    let mut result = json!({"receipt":selected,"verification":"selection_applied",
        "input_sent":true,"selection_sent":true,"search_retried":search_retried});
    if let Some(value) = committed_value {
        result["committed_value"] = value;
    } else {
        result["widget_selection"] = json!({"label":label.trim(),"verification":"collapsed_value_after_selection"});
    }
    Ok(result)
}
