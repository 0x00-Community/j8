(() => {
  const t = (f) => { try { return String(f()); } catch (e) { return e.name; } };
  const out = [];
  const tags = ['default', 'defaul-US', 'abcde', 'abcdefgh', 'abcdefghi', 'abcd', 'DEFAULT', 'default-Latn-US-u-ca-buddhist',
    'default-BU', 'default-US-abcde-x-Foo', 'default-t-en-h0-hybrid', 'default-abcde-abcde', 'abcde-u-nu-arab', 'abc1e',
    'root', 'und', 'und-US', 'x-foo', 'i-default', 'zh-min-nan'];
  for (const tag of tags) {
    out.push(tag);
    out.push(t(() => Intl.getCanonicalLocales(tag)));
    out.push(t(() => new Intl.DateTimeFormat(tag).resolvedOptions().locale));
    out.push(t(() => new Intl.NumberFormat([tag, 'de']).format(1234.5)));
    out.push(t(() => new Intl.PluralRules(tag).select(1)));
    out.push(t(() => new Intl.Collator(tag).compare('a', 'b')));
    out.push(t(() => Intl.Collator.supportedLocalesOf([tag, 'de'])));
    out.push(t(() => 'I'.toLocaleLowerCase(tag)));
    out.push(t(() => {
      const l = new Intl.Locale(tag);
      return [l, l.baseName, l.language, l.script, l.region, l.calendar, l.maximize(), l.minimize()].join(' ');
    }));
    out.push(t(() => {
      const l = new Intl.Locale(tag);
      return [l.getCalendars(), l.getHourCycles(), l.getNumberingSystems(), JSON.stringify(l.getWeekInfo())].join(' ');
    }));
  }
  out.push(t(() => new Intl.Locale('en-US', { language: 'DEFAULT' })));
  out.push(t(() => new Intl.Locale('default', { region: 'us', script: 'latn', calendar: 'buddhist' })));
  out.push(t(() => new Intl.Locale('default', { language: 'de' })));
  out.push(t(() => new Intl.Locale('en', { language: 'abcd' })));
  out.push(t(() => new Intl.Locale(new Intl.Locale('default-US'), { numeric: true })));
  out.push(t(() => Intl.getCanonicalLocales(['default', 'DEFAULT', 'defaults', 'und'])));
  out.push(t(() => new Date(0).toLocaleDateString('default', { timeZone: 'UTC' })));
  out.push(t(() => new Date(0).toLocaleString('default', { timeZone: 'UTC', month: 'long' })));
  out.push(t(() => (1234.5).toLocaleString('default')));
  out.push(t(() => 'b'.localeCompare('a', 'default')));
  out.push(t(() => new Intl.DisplayNames('en', { type: 'language' }).of('DEFAULT')));
  return out.join('\n');
})()
