const out = [];
const print = (...a) => out.push(a.join(" "));
const T=(f)=>{try{f();return 'ok'}catch(e){return e.constructor.name+': '+e.message}};
class A { #p; #m(){} get #g(){return 1} set #s(v){} static #sp=1; static #sm(){} static get #sg(){return 1} static r(o){return o.#p} static w(o){o.#p=1} static m(o){return o.#m} static g(o){return o.#g} static s(o){o.#s=1} static sm(o){return o.#sm} static sg(o){return o.#sg} static sp(o){return o.#sp} static i(o){return #p in o} static im(o){return #m in o} static mw(o){o.#m=1} static gw(o){o.#g=1} static sr(o){return o.#s} static c(o){o.#p()} static smw(o){o.#sm=1}}
for (const k of ['r','w','m','g','s','sm','sg','sp','i','im','mw','gw','sr','c','smw']) for (const v of [{},5,null,undefined,'s',new A,A]) print(k, typeof v==='function'?'A':v instanceof A?'inst':String(v), '|', T(()=>A[k](v)));
class D extends Object { #a; #n(){}; constructor(o){ super(); } } 
class R { constructor(o){return o} } class F extends R { #a=1; } class G extends R { #n(){} } class H extends R { get #n(){return 1} }
const o={}; new F(o); print(T(()=>new F(o))); new G(o); print(T(()=>new G(o))); new H(o); print(T(()=>new H(o))); 
out.join("\n");
