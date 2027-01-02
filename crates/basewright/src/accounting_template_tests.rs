//! The accounting template (`templates/accounting`): it passes the contract
//! check, is offered in the gallery, and its ledger holds on a real database:
//! issuing an invoice posts balanced entries, a receipt cannot pay more than
//! is owed, nobody writes the ledger directly, and a closed period takes no
//! more postings.
use crate::test_support::{self, who};
use basewright_core::auth::{Actor, Scope};
use basewright_core::db::Db;
use basewright_core::{handle, template_list, template_text, users};
use serde_json::{json, Value};

type Res = Result<Value, (u16, String, String)>;
fn call(db: &Db, c: &Value, a: &Actor, method: &str, path: &str, body: Value) -> Res {
    handle(db, c, a, method, &format!("/api/v1/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}
fn post(db: &Db, c: &Value, a: &Actor, ent: &str, body: Value) -> String {
    call(db, c, a, "POST", &format!("records/{}", ent), body).unwrap_or_else(|e| panic!("{} {:?}", ent, e))["id"].as_str().unwrap().to_string()
}
fn get(db: &Db, c: &Value, a: &Actor, ent: &str, id: &str) -> Value {
    call(db, c, a, "GET", &format!("records/{}/{}", ent, id), Value::Null).unwrap()
}
fn patch(db: &Db, c: &Value, a: &Actor, ent: &str, id: &str, body: Value) -> Res {
    call(db, c, a, "PATCH", &format!("records/{}/{}", ent, id), body)
}
fn postings(db: &Db, c: &Value, a: &Actor, q: &str) -> Vec<Value> {
    call(db, c, a, "GET", &format!("records/Posting?{}", q), Value::Null).unwrap()["items"].as_array().unwrap().clone()
}

#[test]
fn the_accounting_template_is_offered_and_its_ledger_balances() {
    let items = template_list()["items"].as_array().unwrap().clone();
    assert!(items.iter().any(|t| t["id"] == "accounting" && t["title"] == "Accounting"), "{:?}", items);
    ledger_balances(test_support::open);
}

#[test]
fn the_accounting_template_works_on_a_host_like_the_worker() {
    ledger_balances(test_support::open_like_worker);
}

fn ledger_balances(open: fn(&str) -> (Db, Value)) {
    let (db, c) = open(&template_text("accounting").unwrap());
    users::ensure(&db).unwrap();
    for n in ["fina", "adam", "cindy"] {
        users::create(&db, n, "a long password 1", Scope::Use).unwrap();
    }
    let fina = who("fina", &["finance_manager"]);
    let adam = who("adam", &["accountant"]);
    let cindy = who("cindy", &["clerk"]);
    // a year opens with its twelve periods
    let fy = post(&db, &c, &fina, "FiscalYear", json!({"code": "FY2026", "starts": "2026-01-01"}));
    patch(&db, &c, &fina, "FiscalYear", &fy, json!({"status": "OPEN"})).unwrap();
    assert_eq!(get(&db, &c, &fina, "FiscalYear", &fy)["period_count"].as_f64(), Some(12.0));
    let nov = call(&db, &c, &fina, "GET", "records/FiscalPeriod?code=2026-11", Value::Null).unwrap()["items"][0]["id"].as_str().unwrap().to_string();
    let acc = |code: &str, name: &str, cat: &str| post(&db, &c, &fina, "Account", json!({"code": code, "name": name, "category": cat}));
    let (bank, ar, sst, sales) = (acc("1010", "Bank", "BANK"), acc("1100", "Trade receivables", "RECEIVABLE"), acc("2200", "SST payable", "TAX_PAYABLE"), acc("4010", "Sales", "SALES"));
    let sv8 = post(&db, &c, &adam, "TaxCode", json!({"code": "SV-8", "description": "Service tax 8%", "usage": "SUPPLY", "tax_type": "SERVICE_TAX", "rate": 8, "account": sst}));
    let cust = post(&db, &c, &cindy, "Customer", json!({"name": "Kedai Maju", "ar_account": ar}));

    // an invoice: 2 x 500 at 8% service tax, issued and posted in one move
    let inv = post(&db, &c, &cindy, "SalesInvoice", json!({"customer": cust, "date": "2026-11-20", "period": nov}));
    post(&db, &c, &cindy, "SalesInvoiceLine", json!({"invoice": inv, "description": "Consulting", "qty": 2, "unit_price": 500, "account": sales, "tax_code": sv8}));
    let issued = patch(&db, &c, &cindy, "SalesInvoice", &inv, json!({"status": "ISSUED"})).unwrap();
    assert_eq!((issued["number"].as_str(), issued["total"].as_f64()), (Some("IV-2026-00001"), Some(1080.0)));
    let ps = postings(&db, &c, &adam, &format!("sales_invoice={}", inv));
    let sum = |k: &str| ps.iter().map(|p| p[k].as_f64().unwrap_or(0.0)).sum::<f64>();
    assert_eq!((ps.len(), sum("debit"), sum("credit")), (3, 1080.0, 1080.0), "{:?}", ps);
    assert_eq!(get(&db, &c, &adam, "Account", &sst)["balance"].as_f64(), Some(80.0));
    // issued means locked
    assert_eq!(patch(&db, &c, &cindy, "SalesInvoice", &inv, json!({"reference": "x"})).unwrap_err().1, "record_locked");

    // the ledger is written only by a document's own posting move
    let direct = call(&db, &c, &cindy, "POST", "records/Posting", json!({"date": "2026-11-20", "period": nov, "account": bank, "category": "BANK", "debit": 5, "net": 5, "source": "SALES", "sales_invoice": inv}));
    assert_eq!(direct.unwrap_err().1, "record_locked");

    // a receipt cannot pay more than the invoice owes
    let rc = post(&db, &c, &cindy, "Receipt", json!({"customer": cust, "date": "2026-11-25", "bank_account": bank, "period": nov}));
    let line = post(&db, &c, &cindy, "ReceiptLine", json!({"receipt": rc, "kind": "INVOICE", "invoice": inv, "amount": 2000}));
    assert_eq!(patch(&db, &c, &cindy, "Receipt", &rc, json!({"status": "POSTED"})).unwrap_err().1, "guard_failed");
    patch(&db, &c, &cindy, "ReceiptLine", &line, json!({"amount": 1080})).unwrap();
    patch(&db, &c, &cindy, "Receipt", &rc, json!({"status": "POSTED"})).unwrap();
    let inv_now = get(&db, &c, &cindy, "SalesInvoice", &inv);
    assert_eq!((inv_now["outstanding"].as_f64(), inv_now["payment_status"].as_str()), (Some(0.0), Some("PAID")));
    assert_eq!(get(&db, &c, &cindy, "Customer", &cust)["balance"].as_f64(), Some(0.0));

    // a closed period takes no more postings
    let nov_rec = get(&db, &c, &fina, "FiscalPeriod", &nov);
    assert_eq!((nov_rec["debit"].as_f64(), nov_rec["credit"].as_f64()), (Some(2160.0), Some(2160.0)));
    assert_eq!(patch(&db, &c, &adam, "FiscalPeriod", &nov, json!({"status": "CLOSED"})).unwrap_err().0, 403);
    patch(&db, &c, &fina, "FiscalPeriod", &nov, json!({"status": "CLOSED"})).unwrap();
    let jv = post(&db, &c, &adam, "JournalEntry", json!({"date": "2026-11-30", "description": "Late accrual", "period": nov}));
    post(&db, &c, &adam, "JournalLine", json!({"entry": jv, "account": bank, "debit": 10}));
    post(&db, &c, &adam, "JournalLine", json!({"entry": jv, "account": sales, "credit": 10}));
    assert_eq!(patch(&db, &c, &adam, "JournalEntry", &jv, json!({"status": "POSTED"})).unwrap_err().1, "guard_failed");
}

/// 6% of 4.75 is 0.285: half a sen goes up. `round` gave 0.28.
#[test]
fn templates_with_tax_round_half_a_sen_up() {
    for name in ["accounting", "distribution"] {
        let text = template_text(name).unwrap();
        assert!(text.contains("round_exact(") && !text.contains("round("), "{name}: amounts use round_exact");
    }
    let (db, c) = test_support::open(&template_text("accounting").unwrap());
    users::ensure(&db).unwrap();
    users::create(&db, "fina", "a long password 1", Scope::Use).unwrap();
    let fina = who("fina", &["finance_manager", "accountant", "clerk"]);
    let acc = |code: &str, cat: &str| post(&db, &c, &fina, "Account", json!({"code": code, "name": code, "category": cat}));
    let (ar, sst, sales) = (acc("1100", "RECEIVABLE"), acc("2200", "TAX_PAYABLE"), acc("4010", "SALES"));
    let sv6 = post(&db, &c, &fina, "TaxCode", json!({"code": "SV-6", "description": "Service tax 6%", "usage": "SUPPLY", "tax_type": "SERVICE_TAX", "rate": 6, "account": sst}));
    let customer = post(&db, &c, &fina, "Customer", json!({"name": "Kedai Maju", "ar_account": ar}));
    let invoice = post(&db, &c, &fina, "SalesInvoice", json!({"customer": customer, "date": "2026-11-20"}));
    let line = post(&db, &c, &fina, "SalesInvoiceLine", json!({"invoice": invoice, "description": "Delivery", "qty": 1, "unit_price": 4.75, "account": sales, "tax_code": sv6}));
    assert_eq!(get(&db, &c, &fina, "SalesInvoiceLine", &line)["tax"].as_f64(), Some(0.29));
    assert_eq!(get(&db, &c, &fina, "SalesInvoice", &invoice)["total"].as_f64(), Some(5.04));
}

/// The check on what is still owed looks at each line alone, so an invoice or
/// a bill is on a receipt or a payment once. Lines without one may repeat.
#[test]
fn a_document_is_paid_by_one_line_of_a_receipt_or_payment() {
    for template in ["accounting", "distribution"] {
        let (db, c) = test_support::open(&template_text(template).unwrap());
        users::ensure(&db).unwrap();
        for n in ["fina", "adam", "cindy"] {
            users::create(&db, n, "a long password 1", Scope::Use).unwrap();
        }
        let fina = who("fina", &["finance_manager"]);
        let adam = who("adam", &["accountant"]);
        let cindy = who("cindy", &["clerk"]);
        let fy = post(&db, &c, &fina, "FiscalYear", json!({"code": "FY2026", "starts": "2026-01-01"}));
        patch(&db, &c, &fina, "FiscalYear", &fy, json!({"status": "OPEN"})).unwrap();
        let nov = call(&db, &c, &fina, "GET", "records/FiscalPeriod?code=2026-11", Value::Null).unwrap()["items"][0]["id"].as_str().unwrap().to_string();
        let acc = |code: &str, cat: &str| post(&db, &c, &fina, "Account", json!({"code": code, "name": cat, "category": cat}));
        let (bank, ar, ap, sales, cost) = (acc("1010", "BANK"), acc("1100", "RECEIVABLE"), acc("2000", "PAYABLE"), acc("4010", "SALES"), acc("6010", "EXPENSE"));
        let customer = post(&db, &c, &cindy, "Customer", json!({"name": "Kedai Maju", "ar_account": ar}));
        let supplier = post(&db, &c, &cindy, "Supplier", json!({"name": "Klang Supplies", "ap_account": ap}));
        let invoice = post(&db, &c, &cindy, "SalesInvoice", json!({"customer": customer, "date": "2026-11-20", "period": nov}));
        post(&db, &c, &cindy, "SalesInvoiceLine", json!({"invoice": invoice, "description": "Consulting", "qty": 1, "unit_price": 100, "account": sales}));
        patch(&db, &c, &cindy, "SalesInvoice", &invoice, json!({"status": "ISSUED"})).unwrap();
        let bill = post(&db, &c, &cindy, "PurchaseBill", json!({"supplier": supplier, "supplier_ref": "B-1", "date": "2026-11-20", "period": nov}));
        post(&db, &c, &cindy, "PurchaseBillLine", json!({"bill": bill, "description": "Paper", "amount": 100, "account": cost}));
        patch(&db, &c, &adam, "PurchaseBill", &bill, json!({"status": "POSTED"})).unwrap();

        let receipt = post(&db, &c, &cindy, "Receipt", json!({"customer": customer, "date": "2026-11-25", "bank_account": bank, "period": nov}));
        let payment = post(&db, &c, &cindy, "Payment", json!({"supplier": supplier, "date": "2026-11-25", "bank_account": bank, "period": nov}));
        for (line, header, id, kind, link, target) in [
            ("ReceiptLine", "receipt", &receipt, "INVOICE", "invoice", &invoice),
            ("PaymentLine", "payment", &payment, "BILL", "bill", &bill),
        ] {
            let paid = json!({header: id, "kind": kind, link: target, "amount": 100});
            post(&db, &c, &cindy, line, paid.clone());
            let refused = call(&db, &c, &cindy, "POST", &format!("records/{line}"), paid).unwrap_err();
            assert_eq!((refused.0, refused.1.as_str()), (422, "not_unique"), "{template} {refused:?}");
            for amount in [5, 5] {
                post(&db, &c, &cindy, line, json!({header: id, "kind": "ADVANCE", "amount": amount}));
            }
        }
        patch(&db, &c, &cindy, "Receipt", &receipt, json!({"status": "POSTED"})).unwrap();
        patch(&db, &c, &cindy, "Payment", &payment, json!({"status": "SUBMITTED"})).unwrap();
        patch(&db, &c, &fina, "Payment", &payment, json!({"status": "POSTED"})).unwrap();
        for (entity, id) in [("SalesInvoice", &invoice), ("PurchaseBill", &bill)] {
            assert_eq!(get(&db, &c, &fina, entity, id)["outstanding"].as_f64(), Some(0.0), "{template} {entity}");
        }
    }
}

#[test]
fn accounting_template_owner_dashboard_reconciles_to_the_reports() {
    let (db, c) = test_support::open(&template_text("accounting").unwrap());
    users::ensure(&db).unwrap();
    users::create(&db, "reviewer", "a long password 1", Scope::Use).unwrap();
    let actor = who("reviewer", &["finance_manager"]);
    let create = |entity, data| post(&db, &c, &actor, entity, data);
    // The dashboard sets its own snapshot clock. Use the same day for stand-alone ageing.
    struct Restore(Option<u64>);
    impl Drop for Restore {
        fn drop(&mut self) {
            basewright_core::set_time(self.0);
        }
    }
    let _restore = Restore(basewright_core::fixed_time());
    basewright_core::set_time(Some(1_795_982_400_000));
    // A case checks the exact catalogue order as the accounts clerk.
    basewright_core::cases::set_scratch(crate::scratch_db);
    let fixture = json!({
        "name":"Owner dashboard for a clerk", "given":{},
        "when":{"view":{"name":"owner_dashboard","as":"clerk","period":"this_month"}},
        "expect":{"view":{"tiles":["net_profit","sales","money_owed","monthly_sales","spending","top_customers","receivables_ageing"]}}
    });
    let result = basewright_core::cases::run(&c, &fixture);
    assert_eq!(result["passed"], true, "{result}");
    let year = create("FiscalYear", json!({"code":"FY2026","starts":"2026-01-01"}));
    patch(&db, &c, &actor, "FiscalYear", &year, json!({"status":"OPEN"})).unwrap();
    let read = |path: &str| call(&db, &c, &actor, "GET", path, Value::Null).unwrap();
    let period = &read("records/FiscalPeriod?code=2026-11")["items"][0]["id"];
    let account = |code, category| create("Account", json!({"code":code,"name":category,"category":category}));
    let ar = account("1100", "RECEIVABLE");
    let sales = account("4010", "SALES");
    let bank = account("1010", "BANK");
    let cost = account("6010", "EXPENSE");
    let customer = create("Customer", json!({"name":"Sample Trading","ar_account":ar}));
    let invoice = |kind, price, due, status| {
        let id = create("SalesInvoice", json!({"kind":kind,"customer":customer,"period":period,"date":"2026-11-01","due_date":due}));
        create("SalesInvoiceLine", json!({"invoice":id,"description":"Service","qty":1,"unit_price":price,"account":sales}));
        if status != "DRAFT" {
            patch(&db, &c, &actor, "SalesInvoice", &id, json!({"status":"ISSUED"})).unwrap();
        }
        if status == "VOID" {
            patch(&db, &c, &actor, "SalesInvoice", &id, json!({"status":"VOID","void_reason":"Duplicate"})).unwrap();
        }
    };
    invoice("INVOICE", 100, "2026-12-31", "ISSUED");
    invoice("INVOICE", 700, "2026-11-02", "ISSUED");
    invoice("CREDIT_NOTE", 50, "2026-11-30", "ISSUED");
    invoice("INVOICE", 200, "2026-11-01", "VOID");
    invoice("INVOICE", 300, "2026-11-01", "DRAFT");
    let entry = create("JournalEntry", json!({"date":"2026-11-01","description":"Expense","period":period}));
    create("JournalLine", json!({"entry":entry,"account":cost,"debit":90}));
    create("JournalLine", json!({"entry":entry,"account":bank,"credit":90}));
    patch(&db, &c, &actor, "JournalEntry", &entry, json!({"status":"POSTED"})).unwrap();

    // 800 issued less 50 credited, 90 spent. The unattached credit leaves both invoices open.
    let board = read("views/owner_dashboard?from=2026-11-01&to=2026-11-30");
    let tiles = board["tiles"].as_array().unwrap();
    assert_eq!(tiles.len(), 7);
    for (tile, (name, measure, expected)) in tiles.iter().zip([
        ("net_profit", "profit", 660.), ("sales", "sales", 750.),
        ("money_owed", "outstanding", 800.), ("monthly_sales", "sales", 750.),
        ("spending", "spending", 90.), ("top_customers", "sales", 750.),
        ("receivables_ageing", "outstanding", 800.),
    ]) {
        assert_eq!(tile["view"], name);
        let result = &tile["result"];
        assert_eq!(result["totals"][0][measure].as_f64(), Some(expected), "{tile}");
        let query = match name {
            "money_owed" | "receivables_ageing" => "",
            "monthly_sales" => "?period=last_12_months",
            _ => "?from=2026-11-01&to=2026-11-30",
        };
        let report = read(&format!("views/{name}{query}"));
        for key in ["date", "rows", "totals", "column_totals"] {
            assert_eq!(result[key], report[key], "{name} {key}");
        }
    }
    assert_eq!(tiles[2]["result"]["totals"][0]["outstanding"], tiles[6]["result"]["totals"][0]["outstanding"]);
    assert_eq!(tiles[4]["result"]["rows"][0]["account"], cost);
    assert_eq!(tiles[4]["result"]["rows"][0]["spending"], 90.);
    assert_eq!(tiles[1]["result"]["totals"][0]["sales"], read("views/sales_by_month?from=2026-11-01&to=2026-11-30")["totals"][0]["sales"]);
    assert_eq!(tiles[6]["result"]["records"], 2);
    let columns = &tiles[6]["result"]["column_totals"];
    assert_eq!(columns[0]["age"], "0 CURRENT");
    assert_eq!(columns[1]["age"], "1 1-30 DAYS");
    assert_eq!(columns[0]["outstanding"], 100.);
    assert_eq!(columns[1]["outstanding"], 700.);
    assert_eq!(tiles[5]["result"]["rows"][0]["sales_invoice.customer"], customer);
    for role in ["clerk", "accountant", "finance_manager", "auditor", "acct_bot"] {
        let reader = who("reviewer", &[role]);
        let answer = call(&db, &c, &reader, "GET", "views/owner_dashboard", Value::Null).unwrap();
        assert_eq!(answer["tiles"].as_array().unwrap().len(), 7, "{role}");
    }
    // The stock roles can all read both sources. Restrict a copy to invoice access only.
    let mut limited = c.clone();
    limited["entities"]["Posting"]["access"] = json!([{"roles":["accountant"],"allow":["read"]}]);
    let reader = who("reviewer", &["auditor"]);
    let partial = call(&db, &limited, &reader, "GET", "views/owner_dashboard", Value::Null).unwrap();
    let names: Vec<_> = partial["tiles"].as_array().unwrap().iter().map(|t| &t["view"]).collect();
    assert_eq!(names, vec!["money_owed", "receivables_ageing"]);
    assert!(!partial.to_string().contains("net_profit"));
    let unassigned = who("reviewer", &[]);
    assert_eq!(call(&db, &c, &unassigned, "GET", "views/owner_dashboard", Value::Null).unwrap_err().0, 404);
}

#[test]
fn crm_template_pipeline_excludes_closed_deals() {
    basewright_core::cases::set_scratch(crate::scratch_db);
    let (_, c) = test_support::open(&template_text("crm").unwrap());
    let mut fixture = json!({
        "name":"Pipeline",
        "given":{"Company":[{"id":"sample","name":"Sample Trading"}],"Deal":[
            {"id":"offer","title":"Deal","company":"sample","amount":800,"stage":"Proposal","probability":25},
            {"id":"closed","title":"Closed deal","company":"sample","amount":500,"stage":"Won","probability":100}
        ]},
        "when":{"view":{"name":"weighted_pipeline"}},
        "expect":{"view":{"records":1,"rows":[{"weighted_amount":200}]}}
    });
    let result = basewright_core::cases::run(&c, &fixture);
    assert_eq!(result["passed"], true, "{result}");
    fixture["when"]["view"]["name"] = json!("sales_pipeline");
    fixture["expect"]["view"] = json!({"tiles":["open_pipeline","weighted_pipeline","pipeline_by_stage"]});
    let board = basewright_core::cases::run(&c, &fixture);
    assert_eq!(board["passed"], true, "{board}");
}

#[test]
fn a_year_ends_twelve_months_after_it_starts() {
    for template in ["accounting", "distribution"] {
        let (db, c) = test_support::open(&template_text(template).unwrap());
        let fina = who("fina", &["finance_manager"]);
        for (n, (starts, ends)) in [("2026-01-01", "2026-12-31"), ("2028-01-01", "2028-12-31"), ("2027-03-01", "2028-02-29"), ("2028-02-01", "2029-01-31"), ("2026-07-01", "2027-06-30"), ("2027-12-01", "2028-11-30")].into_iter().enumerate() {
            let year = post(&db, &c, &fina, "FiscalYear", json!({"code": format!("FY{n}"), "starts": starts}));
            assert_eq!(get(&db, &c, &fina, "FiscalYear", &year)["ends"], ends, "{template}: {starts}");
        }
    }
}
