//! What `a[k]` and `a[k] = v` give in machine code, which reads and writes the elements of arrays itself; what is expected is what V8 gives.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor};
use j8framework::{ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// What it shows, the script and its value.
const CASES: [(&str, &str, &str); 6] = [
    (
        "elements are read at every length and with every kind of key",
        r"const r=[];function g(a,k){return a[k]}
const mk=n=>{const a=[];for(let i=0;i<n;i++)a.push(i*2);return a};
for(const n of [0,1,2,127,128,129,16383,16384,16385,20000]){const a=mk(n);let s=0;for(let i=0;i<n;i++)s+=g(a,i);r.push(n,s,g(a,n),g(a,n-1),g(a,-1),g(a,-0),g(a,0.5),g(a,NaN),g(a,'0'),g(a,'length'),g(a,1e10),g(a,4294967296))}
r.join()",
        r"0,0,,,,,,,,0,,,1,0,,0,,0,,,0,1,,,2,2,,2,,0,,,0,2,,,127,16002,,252,,0,,,0,127,,,128,16256,,254,,0,,,0,128,,,129,16512,,256,,0,,,0,129,,,16383,268386306,,32764,,0,,,0,16383,,,16384,268419072,,32766,,0,,,0,16384,,,16385,268451840,,32768,,0,,,0,16385,,,20000,399980000,,39998,,0,,,0,20000,,",
    ),
    (
        "elements are written where they are, everything else goes its own way",
        r"const r=[];function p(a,k,v){a[k]=v} function ps(a,k,v){'use strict';a[k]=v}
const t=f=>{try{return f()}catch(e){return e.name}};
const mk=n=>{const a=[];for(let i=0;i<n;i++)a.push(i);return a};
for(const n of [0,1,2,127,128,129,16384,16385,20000]){const a=mk(n);for(let i=0;i<n;i++)p(a,i,i&1?{v:i}:'s'+i);for(let i=0;i<n;i++)p(a,i,typeof a[i]==='string'?i+0.5:a[i].v);let s=0;for(let i=0;i<n;i++)s+=a[i];p(a,n,9);p(a,-1,1);p(a,0.5,2);p(a,'0',7);p(a,-0,8);r.push(n,s,a.length,a[n],a[0],Object.keys(a).slice(-3).join('/'))}
const fz=Object.freeze([1,2]),ne=Object.preventExtensions([1]),ro=[1];Object.defineProperty(ro,'length',{writable:false});
const ac=[1,2];Object.defineProperty(ac,0,{get(){return 'g'},set(v){r.push('set'+v)}});
const pr=new Proxy([1],{get:(t,k)=>k==='0'?'pg':t[k],set(t,k,v){r.push('ps'+String(k));t[k]=v;return true}});
const sub=[];sub.length=3;const proto=Object.create({1:'inh'});const u=new Uint8Array(2);const args=(function(){return arguments})(1,2);
class A extends Array{};const ex=new A(1,2,3);
for(let round=0;round<60;round++)for(const o of [fz,ne,ro,ac,pr,sub,proto,u,args,ex,'str',5,{},new Map]){for(const k of [0,1,2]){const w=t(()=>{ps(o,k,round);return 'ok'});if(round>57)r.push(w,String(o[k]))}}
r.push(t(()=>p(null,0,1)),t(()=>p(undefined,0,1)),String(fz),String(ne),String(ro),String(sub),String(u),args.length);
r.join()",
        r"0,0,1,8,8,0/-1/0.5,1,0.5,2,9,8,1/-1/0.5,2,1.5,3,9,8,2/-1/0.5,127,8033,128,9,8,127/-1/0.5,128,8160,129,9,8,128/-1/0.5,129,8288.5,130,9,8,129/-1/0.5,16384,134213632,16385,9,8,16384/-1/0.5,16385,134230016.5,16386,9,8,16385/-1/0.5,20000,199995000,20001,9,8,20000/-1/0.5,set0,ps0,ps1,ps2,set1,ps0,ps1,ps2,set2,ps0,ps1,ps2,set3,ps0,ps1,ps2,set4,ps0,ps1,ps2,set5,ps0,ps1,ps2,set6,ps0,ps1,ps2,set7,ps0,ps1,ps2,set8,ps0,ps1,ps2,set9,ps0,ps1,ps2,set10,ps0,ps1,ps2,set11,ps0,ps1,ps2,set12,ps0,ps1,ps2,set13,ps0,ps1,ps2,set14,ps0,ps1,ps2,set15,ps0,ps1,ps2,set16,ps0,ps1,ps2,set17,ps0,ps1,ps2,set18,ps0,ps1,ps2,set19,ps0,ps1,ps2,set20,ps0,ps1,ps2,set21,ps0,ps1,ps2,set22,ps0,ps1,ps2,set23,ps0,ps1,ps2,set24,ps0,ps1,ps2,set25,ps0,ps1,ps2,set26,ps0,ps1,ps2,set27,ps0,ps1,ps2,set28,ps0,ps1,ps2,set29,ps0,ps1,ps2,set30,ps0,ps1,ps2,set31,ps0,ps1,ps2,set32,ps0,ps1,ps2,set33,ps0,ps1,ps2,set34,ps0,ps1,ps2,set35,ps0,ps1,ps2,set36,ps0,ps1,ps2,set37,ps0,ps1,ps2,set38,ps0,ps1,ps2,set39,ps0,ps1,ps2,set40,ps0,ps1,ps2,set41,ps0,ps1,ps2,set42,ps0,ps1,ps2,set43,ps0,ps1,ps2,set44,ps0,ps1,ps2,set45,ps0,ps1,ps2,set46,ps0,ps1,ps2,set47,ps0,ps1,ps2,set48,ps0,ps1,ps2,set49,ps0,ps1,ps2,set50,ps0,ps1,ps2,set51,ps0,ps1,ps2,set52,ps0,ps1,ps2,set53,ps0,ps1,ps2,set54,ps0,ps1,ps2,set55,ps0,ps1,ps2,set56,ps0,ps1,ps2,set57,ps0,ps1,ps2,TypeError,1,TypeError,2,TypeError,undefined,ok,58,TypeError,undefined,TypeError,undefined,ok,58,TypeError,undefined,TypeError,undefined,set58,ok,g,ok,58,ok,58,ps0,ok,pg,ps1,ok,58,ps2,ok,58,ok,58,ok,58,ok,58,ok,58,ok,58,ok,58,ok,58,ok,58,ok,undefined,ok,58,ok,58,ok,58,ok,58,ok,58,ok,58,TypeError,s,TypeError,t,TypeError,r,TypeError,undefined,TypeError,undefined,TypeError,undefined,ok,58,ok,58,ok,58,ok,58,ok,58,ok,58,TypeError,1,TypeError,2,TypeError,undefined,ok,59,TypeError,undefined,TypeError,undefined,ok,59,TypeError,undefined,TypeError,undefined,set59,ok,g,ok,59,ok,59,ps0,ok,pg,ps1,ok,59,ps2,ok,59,ok,59,ok,59,ok,59,ok,59,ok,59,ok,59,ok,59,ok,59,ok,undefined,ok,59,ok,59,ok,59,ok,59,ok,59,ok,59,TypeError,s,TypeError,t,TypeError,r,TypeError,undefined,TypeError,undefined,TypeError,undefined,ok,59,ok,59,ok,59,ok,59,ok,59,ok,59,TypeError,TypeError,1,2,59,59,59,59,59,59,59,2",
    ),
    (
        "what a getter, a proxy or the prototype gives is asked for each time",
        r"let n=0;const a=[1,,3];Object.defineProperty(Array.prototype,1,{get(){return ++n},configurable:true});const g=(o,k)=>o[k];let s='';for(let i=0;i<200;i++)s=g(a,1)+','+g(a,0)+','+g([5],1);delete Array.prototype[1];s+'|'+n+'|'+g(a,1)",
        r"399,1,400|400|undefined",
    ),
    (
        "arrays, typed arrays and strings take turns at one place",
        r"const g=(o,k)=>o[k];const all=[[1,2],new Float64Array([3,4]),'ab',{0:5,1:6},new Uint8Array([7,8]),(function(){return arguments})(9,10)];let s='';for(let i=0;i<600;i++){const v=g(all[i%6],i&1);if(i>587)s+=v+','}s",
        r"1,4,a,6,7,10,1,4,a,6,7,10,",
    ),
    (
        "an array that shrinks and grows under a loop",
        r"const a=[];for(let i=0;i<300;i++)a.push(i);let s=0;for(let i=0;i<300;i++){if(i===100)a.length=50;if(i===200)a[49]=1000,a[50]=7;const v=a[i%60];s+=v===undefined?1:v}s",
        r"8624",
    ),
    (
        "objects stored in an old array stay alive",
        r"const a=[];for(let i=0;i<200;i++)a.push(null);const put=(k,v)=>{a[k]=v};for(let r=0;r<200;r++)for(let i=0;i<200;i++)put(i,{r,i,t:'x'+i});let s=0;for(let i=0;i<200;i++)s+=a[i].r*1000+a[i].i+a[i].t.length;s",
        r"39820590",
    ),
];

#[test]
fn elements_are_read_and_written_right() {
    let platform = DefaultPlatform::default();
    for (how, tier) in [("interpreted", None), ("compiled at once", Some(0)), ("compiled later", Some(50))] {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let executor = tier.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
            let js = set.spawn(executor, &Builtins);
            for (what, text, want) in CASES {
                let text = format!("globalThis.got = (0, eval)({text:?})");
                js.eval(&Source { text: &text, file: "elements.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{what}, {how}: {e:?}"));
                js.enter(|a| {
                    let got = a.get_named(Value::Object(a.context.global), "got").and_then(|v| a.to_string(v)).expect("a string");
                    assert_eq!(&**got, want, "{what}, {how}");
                });
            }
        });
    }
}
