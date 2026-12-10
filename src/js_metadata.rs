pub const METADATA_SCRIPT: &str = r###"({maxItems, maxChars, elementSelectors}) => {
            const unicodeSafe = (value) => {
                let result = "";
                for (let index = 0; index < value.length; index += 1) {
                    const code = value.charCodeAt(index);
                    if (code >= 0xD800 && code <= 0xDBFF) {
                        const next = value.charCodeAt(index + 1);
                        if (next >= 0xDC00 && next <= 0xDFFF) {
                            result += value[index] + value[index + 1];
                            index += 1;
                        } else {
                            result += "�";
                        }
                    } else if (code >= 0xDC00 && code <= 0xDFFF) {
                        result += "�";
                    } else {
                        result += value[index];
                    }
                }
                return result;
            };
            const clean = (value, limit = maxChars) =>
                typeof value === "string"
                    ? unicodeSafe(value.trim().slice(0, limit))
                    : null;
            const attr = (selector, name = "content") =>
                clean(document.querySelector(selector)?.getAttribute(name));
            const sample = (items, limit, transform) => {
                const result = [];
                for (const item of items) {
                    const value = transform(item);
                    if (value) result.push(value);
                    if (result.length >= limit) break;
                }
                return result;
            };
            const pairs = (attribute, keyPrefix) => {
                const result = {};
                for (const element of document.querySelectorAll(`meta[${attribute}]`)) {
                    const key = clean(element.getAttribute(attribute), 128);
                    const value = clean(element.getAttribute("content"));
                    if (key && key.startsWith(keyPrefix) && value && !(key in result)) result[key] = value;
                    if (Object.keys(result).length >= 32) break;
                }
                return result;
            };
            const links = document.querySelectorAll("a[href]");
            const images = document.images;
            const result = {
                title: clean(document.title),
                description: attr('meta[name="description"]'),
                canonical_url: attr('link[rel="canonical"]', "href"),
                language: clean(document.documentElement.lang, 64),
                robots: attr('meta[name="robots"]'),
                theme_color: attr('meta[name="theme-color"]'),
                open_graph: pairs("property", "og:"),
                twitter: pairs("name", "twitter:"),
                fonts: sample(document.fonts || [], maxItems, (font) => ({
                            family: clean(font.family, 256),
                            style: clean(font.style, 64),
                            weight: clean(font.weight, 64),
                            status: clean(font.status, 32)
                        })),
                icons: sample(
                    document.querySelectorAll('link[rel~="icon"][href]'),
                    16,
                    (element) => ({
                        rel: clean(element.getAttribute("rel"), 64),
                        href: clean(element.href),
                        sizes: clean(element.getAttribute("sizes"), 64),
                        type: clean(element.getAttribute("type"), 128)
                    })
                ),
                headings: sample(
                    document.querySelectorAll("h1,h2,h3,h4,h5,h6"),
                    maxItems,
                    (element) => {
                        const text = clean(element.textContent);
                        return text ? {
                        level: Number(element.tagName.slice(1)),
                            text
                        } : null;
                    }
                ),
                links: {
                    total: links.length,
                    sample: sample(links, maxItems, (element) => ({
                        text: clean(element.textContent, 512),
                        href: clean(element.href)
                    }))
                },
                images: {
                    total: images.length,
                    sample: sample(images, maxItems, (element) => ({
                        src: clean(element.currentSrc || element.src),
                        alt: clean(element.alt, 512),
                        width: Number(element.naturalWidth || element.width || 0),
                        height: Number(element.naturalHeight || element.height || 0)
                    }))
                },
                forms: sample(document.forms, maxItems, (form) => ({
                    action: clean(form.action),
                    method: clean(form.method, 16),
                    controls: form.elements.length
                })),
                structured_data: sample(
                    document.querySelectorAll('script[type="application/ld+json"]'),
                    16,
                    (element) => clean(element.textContent)
                )
            };
            if (elementSelectors.length) {
                let remaining = maxItems;
                result.elements = elementSelectors.map((selector) => {
                    const safeSelector = unicodeSafe(selector);
                    let matches;
                    try {
                        matches = document.querySelectorAll(selector);
                    } catch {
                        return {selector: safeSelector, error: "invalid_selector", results: []};
                    }
                    const results = remaining > 0 ? sample(matches, remaining, (element) => {
                        const bounds = element.getBoundingClientRect();
                        return {
                            text: clean(element.textContent),
                            html: clean(element.innerHTML),
                            attributes: sample(element.attributes, 32, (attribute) => ({
                                name: clean(attribute.name, 128),
                                value: clean(attribute.value)
                            })),
                            left: bounds.left,
                            top: bounds.top,
                            width: bounds.width,
                            height: bounds.height
                        };
                    }) : [];
                    remaining -= results.length;
                    return {selector: safeSelector, total: matches.length, results};
                });
            }
            return result;
        }"###;
