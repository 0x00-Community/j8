use alloc::boxed::Box;
use alloc::sync::Arc;
use core::hash::BuildHasher;
use std::hash::RandomState;

use crate::compiler::{DebugInfo, Program};
use j8framework::{Error, ModuleInfo, Source};
use j8lockfree::Chain;

#[derive(PartialEq, Eq)]
struct Key {
    file: Box<str>,
    len: usize,
    hash: [u64; 2],
    debug: DebugInfo,
}

struct Entry<T> {
    key: Key,
    code: Program,
    info: T,
}

impl<T> Entry<T> {
    fn module(&self) -> Program {
        self.code.clone()
    }
}

#[derive(Default)]
pub struct CodeCache {
    seeds: [RandomState; 2],
    scripts: Chain<Entry<()>>,
    modules: Chain<Entry<Arc<ModuleInfo>>>,
}

impl CodeCache {
    pub fn shared() -> Arc<Self> {
        Arc::default()
    }

    pub(crate) fn script(&self, src: &Source<'_>, debug: DebugInfo) -> Result<Program, Error> {
        let key = self.key(src, debug);
        if let Some(e) = self.scripts.iter().find(|e| e.key == key) {
            return Ok(e.module());
        }
        let module = Program::script(src, debug)?;
        self.scripts.push(Entry { key, code: module.clone(), info: () });
        Ok(module)
    }

    pub(crate) fn module(&self, src: &Source<'_>, debug: DebugInfo) -> Result<(Program, Arc<ModuleInfo>), Error> {
        let key = self.key(src, debug);
        if let Some(e) = self.modules.iter().find(|e| e.key == key) {
            return Ok((e.module(), Arc::clone(&e.info)));
        }
        let (module, info) = Program::module(src, debug)?;
        let info = Arc::new(info);
        self.modules.push(Entry { key, code: module.clone(), info: Arc::clone(&info) });
        Ok((module, info))
    }

    fn key(&self, src: &Source<'_>, debug: DebugInfo) -> Key {
        Key { file: src.file.into(), len: src.text.len(), hash: self.seeds.each_ref().map(|s| s.hash_one(src.text)), debug }
    }
}
