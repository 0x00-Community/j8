// Strings of halves of surrogate pairs through everything that takes or makes a string: for every operation a digest of what 40 random
// calls give, by code units.
(() => {
let x = 2654435761; const r=n=>{x^=x<<13;x>>>=0;x^=x>>>17;x^=x<<5;x>>>=0;return x%n};
const U=['a','B','\ud83d','\ude00','\u00e9','\ufffd','\udbfe','\udfff','\udbff','\udc00','e\u0301',' ','$','&','"','\u2028'];
const S=n=>{let s='';for(let k=r(n);k>0;k--)s+=U[r(U.length)];return s};
const u=v=>typeof v=='string'?'s:'+Array.from({length:v.length},(_,i)=>v.charCodeAt(i).toString(16)).join('.'):Array.isArray(v)?'['+v.map(u).join()+']':v&&typeof v=='object'?JSON.stringify(Object.entries(v).map(([a,b])=>[u(a),u(b)])):String(v);
const one=()=>U[r(U.length)];
const re=()=>{const p=[()=>'.',()=>'(.)',()=>'[^a]',()=>'\\ud83d',()=>'\\ude00',()=>one().replace(/[$]/,'\\$&'),()=>'(?<n>.)',()=>'.*?',()=>'\\W',()=>'(?:)',()=>'[\\ud83d\\ude00]',()=>'\\s',()=>'.$',()=>'^.'];let s='';for(let k=1+r(3);k>0;k--)s+=p[r(p.length)]();try{return new RegExp(s,['','g','u','gi','iu','gu','s','y'][r(8)]+'')}catch{return /./g}};
const N=()=>r(12)-3;
const T={
 split:()=>S(8).split(S(3)),splitn:()=>S(8).split(S(2),r(4)),splite:()=>S(8).split('').join(''),join:()=>[S(3),S(3),S(3)].join(S(3)),concat:()=>S(3).concat(S(3),S(3)),repeat:()=>S(4).repeat(r(4)),
 indexOf:()=>S(8).indexOf(S(3),N()),lastIndexOf:()=>S(8).lastIndexOf(S(3)),lastIndexOf2:()=>S(8).lastIndexOf(S(2),N()),includes:()=>S(8).includes(S(3)),starts:()=>S(4).startsWith(S(2),r(3)),ends:()=>S(4).endsWith(S(2)),
 replace:()=>S(8).replace(S(2),S(3)),replaceAll:()=>S(8).replaceAll(S(2),S(3)),replF:()=>S(8).replaceAll(S(2),(m,i)=>m+i),slice:()=>S(8).slice(N(),N()),sub:()=>S(8).substring(N(),N()),substr:()=>S(8).substr(N(),N()),
 trim:()=>S(6).trim(),trimS:()=>S(6).trimStart(),trimE:()=>S(6).trimEnd(),lower:()=>S(6).toLowerCase(),upper:()=>S(6).toUpperCase(),ll:()=>S(6).toLocaleLowerCase(),lu:()=>S(6).toLocaleUpperCase('tr'),
 norm:()=>S(6).normalize(['NFC','NFD','NFKC','NFKD'][r(4)]),wf:()=>S(6).toWellFormed(),iwf:()=>S(3).isWellFormed(),at:()=>S(6).at(N()),charAt:()=>S(6).charAt(N()),cc:()=>S(6).charCodeAt(N()),cp:()=>S(6).codePointAt(N()),
 it:()=>[...S(8)],from:()=>Array.from(S(6)),pad:()=>S(4).padStart(r(12),S(3)),padE:()=>S(4).padEnd(r(12),S(3)),lt:()=>S(3)<S(3),eq:()=>{const a=S(4);return a===a.split('').join('')},cmp:()=>[S(3),S(3),S(3),S(2)].sort(),
 json:()=>JSON.stringify({[S(3)]:S(5)}),jsonp:()=>JSON.parse(JSON.stringify([S(5),{[S(3)]:S(3)}])),jsonr:()=>JSON.parse('['+JSON.stringify(S(5))+']'),raw:()=>String.raw({raw:[S(3),S(3),S(3)]},S(3),S(3)),tpl:()=>`${S(3)}-${S(3)}${S(3)}`,plus:()=>S(3)+S(3)+S(3),
 key:()=>Object.keys({[S(3)]:1,[S(3)]:2}),map:()=>[...new Set([S(2),S(2),S(2),S(1)])],esc:()=>escape(S(5)),unesc:()=>unescape(escape(S(5))),uri:()=>{try{return encodeURIComponent(S(4))}catch(e){return e.name}},resc:()=>RegExp.escape(S(4)),
 test:()=>re().test(S(6)),match:()=>{const m=S(8).match(re());return m&&[...m]},matchAll:()=>{const q=re();return q.global?[...S(8).matchAll(q)].map(m=>[...m,m.index]):0},rrepl:()=>S(8).replace(re(),S(3)),rrepl2:()=>S(8).replace(re(),"[$&$1$`$'$<n>]"),rreplf:()=>S(8).replace(re(),(...a)=>a.slice(0,-1).map(String).join('|')),rsplit:()=>S(8).split(re()),search:()=>S(8).search(re()),
 src:()=>String(new RegExp(RegExp.escape(S(3)))),err:()=>String(new Error(S(3))),errn:()=>{const e=new Error(S(2));e.name=S(2);return String(e)},tag:()=>String({[Symbol.toStringTag]:S(3)}),sym:()=>Symbol(S(3)).toString(),anchor:()=>S(3).anchor(S(3)),arr:()=>String([S(2),[S(2)]]),loc:()=>[S(2),S(2)].toLocaleString(),tj:()=>new Uint8Array(3).join(S(2)),fn:()=>{const k=S(3);return {[k]:()=>1}[k].name},fnb:()=>{const k=S(3);return {[k]:()=>1}[k].bind().name},get:()=>{const k=S(2);return Object.getOwnPropertyDescriptor({get [k](){return 1}},k).get.name},
 big:()=>{const s=('x'.repeat(40)+S(4)).repeat(3);return s.slice(38,90)+s.lastIndexOf(S(2))},ev:()=>eval(JSON.stringify(S(5))),num:()=>Number(S(2)),grp:()=>Object.keys(Object.groupBy([S(2),S(2)],q=>q)),pint:()=>parseInt(S(2)),err2:()=>{try{null[S(2)]}catch(e){return e.message.length}},cap:()=>{/(.)(.)/.exec(S(5));return [RegExp.$1,RegExp.$2,RegExp["$`"],RegExp["$'"]]},
 list:()=>new Intl.ListFormat('en').format([S(3),S(3)]),listp:()=>new Intl.ListFormat('en').formatToParts([S(3),S(3)]).map(p=>p.value),
};
const digest = text => { let h = 2166136261; for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 16777619); return (h >>> 0).toString(16); };
return Object.keys(T).map(k => { let all = ''; for (let i = 0; i < 40; i++) { try { all += u(T[k]()) + '\n'; } catch (e) { all += e.name + '\n'; } } return k + ' ' + digest(all); }).join('\n');
})()
