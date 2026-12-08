// Copyright © 2026 Jalapeno Labs

/**
 * The English ordinal suffixes, by the category `Intl.PluralRules` names.
 *
 * `one` is 1st, 21st, 31st; `two` is 2nd and 22nd; `few` is 3rd and 23rd;
 * everything else is `th`, 11th through 13th included.
 */
const ENGLISH_ORDINAL_SUFFIX = {
  one: 'st',
  two: 'nd',
  few: 'rd',
  other: 'th',
  zero: 'th',
  many: 'th',
} as const satisfies Record<Intl.LDMLPluralRule, string>

/**
 * Formats a document's version as the date people read, such as `December 7th 2026`.
 *
 * The version is an instant in UTC and is formatted in UTC, so a document
 * published at midnight never reads as the day before to someone west of
 * Greenwich. English gets the house format with an ordinal day; another
 * locale gets its own long date, because ordinals are not portable.
 */
export function formatLegalDate(version: string, locale = 'en-US'): string {
  const date = new Date(version)
  if (Number.isNaN(date.getTime())) {
    console.debug('formatLegalDate received a version that is not a date', version)
    return version
  }

  if (!locale.toLowerCase().startsWith('en')) {
    return new Intl.DateTimeFormat(locale, { dateStyle: 'long', timeZone: 'UTC' }).format(date)
  }

  const month = new Intl.DateTimeFormat('en-US', { month: 'long', timeZone: 'UTC' }).format(date)
  const day = date.getUTCDate()
  const suffix = ENGLISH_ORDINAL_SUFFIX[new Intl.PluralRules('en-US', { type: 'ordinal' }).select(day)]
  return `${month} ${day}${suffix} ${date.getUTCFullYear()}`
}
