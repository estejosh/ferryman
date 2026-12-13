const vendor = new URL('../vendor/', import.meta.url).href;
export async function resolve(specifier, context, next) {
  if (specifier.startsWith('@noble/')) return next(vendor + specifier, context);
  return next(specifier, context);
}
