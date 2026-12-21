# `install-check`: whether a listing installs on core as published, for its publisher and for the store's queue
#
# Runs in bin/store-checkout's own namespace (store_tools.py loads it there), where it was written: it uses
# and is used by that file's functions by their plain names.

INSTALL_CHECK_WAIT = 30 * 60  # the store hands a claimed install check out again after two hours: the rest is for the check itself


def cmd_install_check(box, store, args):
    listing, claim = None, None
    if getattr(args, "claim_file", None):
        claim = read_json_file(args.claim_file) or {}
        listing = claimed_listing(claim)
    elif args.manifest:
        listing = json.loads(Path(args.manifest).read_text())
    elif store.ok:
        for t in ("feature", "engine_update", "fork"):
            try:
                r = store.api("get", {"targetType": t, "idOrSlug": args.target})
            except RuntimeError:
                continue
            listing = r.get(t) or r.get("feature") or r.get("engineUpdate") or r.get("fork")
            if listing:
                listing["itemType"] = t
                break
    if not listing:
        die(f"listing {args.target} not found")
    slug = listing.get("slug") or args.target
    item = {"itemType": listing.get("itemType", "feature"), "slug": slug, "title": listing.get("title", slug),
            "repoUrl": listing.get("repoUrl") or (listing.get("codeLocations") or [{}])[0].get("repoUrl", ""),
            "ref": listing.get("ref") or listing.get("branch") or "main", **{k: listing[k] for k in
            ("commitSha", "commitShas", "codeLocations", "settingsPatch", "scriptSource", "install") if k in listing}}
    order = {"id": f"install-check-{slugify(slug, 30)}", "items": [item], "userPreferences": "", "localOnly": True, "kind": "install_check"}
    shutil.rmtree(box.runs / short_id(order["id"]), ignore_errors=True)
    inst = item.get("install") or {}
    run = Run(box, order, store=None)
    run.activity_store = store if store.ok else None
    if claim is not None:
        run.display_by = time.time() + INSTALL_CHECK_WAIT
    refused = []
    pieces = checked_pieces(inst.get("pieces"), refused)
    checks, done = plan_checks(inst.get("behaviorChecks")), None
    if pieces and checks and not refused:
        seed_plan(run, item, pieces, checks, "for its owner")
        if getattr(args, "revision", None) in (None, inst.get("revision")) and not args.with_branch:
            done = prior_pass(run, run.load("plan.json"))
    args.no_adopt = True
    if done:  # this box already passed this revision on this core: close the check with that run instead of another
        write_pieces(run, run.load("plan.json"))
        run.report.update(verified=True, asPublished=True, baseCommitSha=box.core_sha(), checks=[{**c, "item": slug} for c in done[0][1]["checks"]])
        run.set("verified", f"This box already passed it on core {box.core_sha()[:12]} ({done[0][1]['at']})", local=True)
    else:
        try:
            cmd_run(box, run, args)
        except SystemExit:
            pass
    rep = run.load("report.json") or {}
    if rep.get("notRun"):  # says nothing about the listing: no result, and a claimed check goes back to the queue
        print(json.dumps({"listing": slug, "status": rep.get("status"), "message": rep.get("message")}, indent=2))
        if claim is not None and store.token and args.check_id:
            try:
                store.action("release_install_check", checkId=args.check_id)
            except Exception as e:  # noqa: BLE001
                print(f"store-checkout: release_install_check: {e}", file=sys.stderr)
        return 2
    # Only a run of everything as published passes: one that had to be adapted says the published revision needs it, and
    # goes to the owner as a variant.
    passed = bool(rep.get("verified")) and rep.get("status") != "failed" and bool(rep.get("asPublished"))
    if rep.get("verified") and not passed:
        rep["message"] = "Its checks passed, but not as published: " + ("it was adapted to this core" if rep.get("adaptations") else "not all of it ran here")
    print(json.dumps({"listing": slug, "status": rep.get("status"), "message": rep.get("message")}, indent=2))
    if rep.get("blocked"):  # the store knows only passed and failed, and this is neither: it hears nothing, and the claim runs out
        f = box.runs / "blocked.json"
        write_json(f, [*(read_json_file(f) or []), blocked_key(box, slug, args.revision or inst.get("revision"))][-200:])
    elif claim is not None and store.runner() and not args.no_report:
        report_install_check_result(box, store.runner(), run, rep, passed, args.check_id)
    elif store.ok and not args.no_report:
        try:
            ref = {"itemType": "engine_update" if item["itemType"] == "engine_update" else "feature", "slug": slug}
            checks = [{"id": str(c.get("id"))[:80], "passed": bool(c.get("passed")), "note": str(c.get("note") or "")[:2000],
                       **({"mediaId": c["mediaIds"][0]} if c.get("mediaIds") else {})} for c in rep.get("checks") or []]
            adapt = rep.get("adaptations") or []
            body = {"listing": ref, "coreSha": box.core_sha(), "status": "passed" if passed else "failed", "checks": checks,
                    **({"checkId": args.check_id} if getattr(args, "check_id", None) else {}),
                    **({"revision": args.revision or inst.get("revision")} if (getattr(args, "revision", None) or inst.get("revision")) else {})}
            if adapt and adapt[0].get("pieces"):
                body["adaptations"] = {"pieces": adapt[0]["pieces"], "note": adapt[0]["note"][:4000]}
            store.action("report_install_check", **body)
            for a in adapt:
                if a.get("pieces") and a.get("note"):
                    store.action("offer_variant", listing=ref, coreSha=box.core_sha(), fromOrderId=order["id"],
                                 pieces=a["pieces"], note=a["note"][:4000])
        except Exception as e:  # noqa: BLE001
            print(f"store-checkout: could not report the install check: {e}", file=sys.stderr)
    stop_instance(run)
    return 0 if passed else 2


def report_install_check_result(box, runner, run, rep, passed, check_id):
    """An install check claimed through the runner protocol reports with `result` and its checkId."""
    core = rep.get("baseCommitSha") or box.core_sha()
    report = {**wire_report(rep), "baseCommitSha": core}
    try:
        if passed:
            runner.result("ready", report, result=result_payload(run), check_id=check_id)
        else:
            runner.result("failed", report, check_id=check_id)
    except Exception as e:  # noqa: BLE001
        print(f"store-checkout: could not report the install check: {e}", file=sys.stderr)


def publish_waiting(box):
    """Whether a publish started on this box is queued for its turn: background install checks never jump it."""
    for f in box.runs.glob("publish-*/status.json"):
        s = read_json_file(f) or {}
        if s.get("status") == "queued" and alive(s.get("pid")):
            return True
    return False


def claimed_listing(claim):
    """The listing an install check is of, from the claim's package."""
    pkg, lst = (claim.get("packages") or [{}])[0], (claim.get("listings") or [{}])[0]
    return {**(pkg.get("legacy") or {}), **{k: v for k, v in pkg.items() if k != "legacy" and v is not None},
            "title": pkg.get("title") or lst.get("title"), "itemType": pkg.get("itemType") or lst.get("itemType") or "feature"}


def blocked_key(box, slug, revision):
    """What a blocked install check is remembered by: the same one isn't paid for twice."""
    return [slug, str(revision or ""), box.core_sha()]


def start_install_check(box, c):
    """An install check the store gave this box's runner (claim kind `install_check`): `install-check` from the claim."""
    check = c.get("check") or {}
    slug = (check.get("listing") or {}).get("slug")
    if not (LISTING_SLUG_RE.match(str(slug)) and UUID_RE.match(str(check.get("id")))):
        return {"started": None, "reason": "the store sent an install check this runner can't read", "error": True}
    asked = check["revision"] if re.match(r"^[0-9a-f]{6,64}$", str(check.get("revision"))) else None
    if not test_internet(box) and blocked_key(box, slug, asked or (claimed_listing(c).get("install") or {}).get("revision")) in (read_json_file(box.runs / "blocked.json") or []):
        return {"started": None, "reason": f"the install check of {slug} {NO_INTERNET}"}
    short = short_id(f"install-check-{slugify(slug, 30)}")
    (box.runs / short).mkdir(parents=True, exist_ok=True)
    claim_file = box.runs / short / "claim.json"
    write_json(claim_file, c)
    rev = ["--revision", asked] if asked else []
    pid = spawn_detached(runner_argv(box) + ["install-check", slug, "--check-id", check["id"], "--claim-file", str(claim_file), *rev],
                         box.runs / short / "runner.log")
    write_json(box.runs / "spawned.json", {"pid": pid, "order": short, "kind": "install_check", "gives_way": "install-check", "at": now(), "checkId": check["id"]})
    return {"started": "install-check", "listing": slug, "pid": pid}
