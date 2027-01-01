let out=[]; const L=x=>out.push(x);
function a(x){ switch(x){ case 1: return 'a1'; case 2: case 3: return 'a23'; default: return 'ad'; case 5: return 'a5'; case 7: return 'a7'; case -1: return 'am'; case 0: return 'a0' } }
for (const v of [1,2,3,4,5,6,7,8,-1,0,-0,1.5,NaN,Infinity,-Infinity,'1',null,undefined,true,1n,{},1e30,-1e30,2**32+1,2**31,-(2**31)]) L(a(v));
function b(x){ let r=''; switch(x){ case 1: r+='1'; case 2: r+='2'; break; case 3: r+='3'; case x+0: r+='x'; case 10: case 11: case 12: case 13: r+='t'; case 14: { let q=r; r+=q; break } case 11: r+='dup'; } return r }
for (let i=0;i<20;i++) L(b(i));
function c(x){ let n=0; switch(x){ case 1000000: n=1; break; case 1: n=2; break; case 2: n=3; break; case 3:n=4;break; case 4:n=5;break; case 5000:n=6;break; case 5001:n=7;break; case 5002:n=8;break; case 5005:n=9;break; case 2147483647:n=10;break; case -2147483648:n=11;break; case -2147483647:n=12;break; case -2147483646:n=13;break; case -2147483645:n=14;break; case 1e10:n=15;break; case 0.5:n=16; } return n }
for (const v of [1,2,3,4,5,5000,5001,5002,5003,5005,5006,1e6,2147483647,2147483648,-2147483648,-2147483649,-2147483647,-2147483646,-2147483645,-2147483644,1e10,0.5]) L(c(v));
function* g(x){ switch(x){ case 0: yield 'g0'; case 1: yield 'g1'; break; case 2: yield* g(0); case 3: try { yield 3; break } finally { yield 'f' } case 4: return 4 } }
for (let i=0;i<6;i++) L([...g(i)].join());
function dead(x){ return x; switch(x){ case 1: x++; case 2: x++; case 3: x++; case 4: var h=1; function k(){} } return h }
L(dead(4)); L(String(dead(9)));
function dead2(x){ for(;;){ if (x) break; else { break; switch(x){case 0: case 1: case 2: case 3: L('no')} } } return x } L(dead2(0));
function clos(x){ const fs=[]; for (let i=0;i<6;i++) switch(i){ case 0: let t=i; fs.push(()=>t+x); break; case 1: fs.push(()=>{ try { return t } catch (e) { return e.name } }); break; case 2: case 3: continue; case 4: fs.push(()=>i); default: fs.push(()=>-i) } return fs.map(f=>f()) } L(clos(3).join());
lab: for (let i=0;i<9;i++){ switch(i){ case 0: continue lab; case 1: case 2: case 3: L('l'+i); break; case 4: case 6: case 8: break lab; } L('after'+i) }
function th(x){ switch(x){ case 0: case 1: case 2: case 3: case y: return 1; case 9: let y=2; } return 0 } L(th(3)); try{ L(th(5)) }catch(e){ L(e.name+e.message) }
let big='switch(x){'; for (let i=0;i<3000;i++) big+=`case ${i*7%3001*3}: return ${i};`; const bf=new Function('x',big+'} return -1'); let s=0; for (let i=-5;i<9100;i++) s=(s*31+bf(i))|0; L(s);
let big2='switch(x){'; for (let i=0;i<3000;i++) big2+=`case ${i*i}: return ${i};`; const bf2=new Function('x',big2+'} return -1'); s=0; for (let i=-5;i<3000;i++) s=(s*31+bf2(i*i)+bf2(i))|0; L(s);
function ev(x){ switch(eval('x')){ case 3: return eval('x+1'); case 4: case 5: case 6: return 's'; } } L(ev(3)); L(ev(6)); L(String(ev(7)));
out.join('\n');
