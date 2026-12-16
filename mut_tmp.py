import subprocess,sys,shutil
F='src/approvals/inert.rs'
M={
'M1 expansion/command substitution (dynamic|split|$)':("if w.dynamic || w.split || w.text.contains(['$', '`']) {","if false {"),
'M2 glob':("'*', '?', '[', '{', '}',","'{', '}',"),
'M3 brace':("'*', '?', '[', '{', '}',","'*', '?', '[',"),
'M4 history bang':("'!', '#', '$'","'#', '$'"),
'M5 tilde':('!outside.starts_with(\'~\') || outside == "~" || outside.starts_with("~/")',"true"),
'M6 leading =':(" || outside.starts_with('=')",""),
'M7 nameref':('matches!(name, "declare" | "local" | "typeset")',"false"),
'M8 prefix-runner payload':("program.is_none() && PAYLOAD_PROGRAMS.contains(&name)","false"),
'M9 underscore assignment':("shell::is_assignment(text) && text.ends_with(\"=_\")","false"),
'M10 whole predicate unused':("if !command_words_literal(raw, cmds, &programs) {","if false {"),
}
which=sys.argv[1:]
orig=open(F).read()
for k,(a,b) in M.items():
    if which and k.split()[0] not in which: continue
    if a not in orig: print(k,"PATTERN MISSING"); continue
    open(F,'w').write(orig.replace(a,b,1))
    t = '--lib approvals' if not k.startswith('M10') else '--lib approvals'
    out=subprocess.run("CARGO_PROFILE_DEV_DEBUG=0 cargo test --lib approvals 2>&1 | grep -E '^test .* FAILED|error(\\[|:)'",shell=True,capture_output=True,text=True).stdout
    print(k,'=>',out.strip().replace('\n',' | ') or 'SURVIVED (lib)',flush=True)
    if k.startswith('M10') or 'SURVIVED' in (out or 'SURVIVED'):
        out2=subprocess.run("CARGO_PROFILE_DEV_DEBUG=0 cargo test --test approvals_guard 2>&1 | grep -E '^test .* FAILED|error(\\[|:)'",shell=True,capture_output=True,text=True).stdout
        print('   guard:',out2.strip().replace('\n',' | ') or 'SURVIVED (guard)',flush=True)
open(F,'w').write(orig)
