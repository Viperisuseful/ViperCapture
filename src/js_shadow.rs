pub const SHADOW_SERIALIZE_SCRIPT: &str = r###"() => {
                    const visit = (source, clone) => {
                        for (let index = 0; index < source.children.length; index += 1) {
                            const sourceChild = source.children[index];
                            const cloneChild = clone.children[index];
                            if (!cloneChild) continue;
                            visit(sourceChild, cloneChild);
                            if (sourceChild.shadowRoot) {
                                const template = document.createElement("template");
                                template.setAttribute("shadowrootmode", sourceChild.shadowRoot.mode);
                                template.innerHTML = sourceChild.shadowRoot.innerHTML;
                                visit(sourceChild.shadowRoot, template.content);
                                cloneChild.prepend(template);
                            }
                        }
                    };
                    const clone = document.documentElement.cloneNode(true);
                    visit(document.documentElement, clone);
                    const doctype = document.doctype
                        ? new XMLSerializer().serializeToString(document.doctype)
                        : "";
                    return doctype + clone.outerHTML;
                }"###;

pub const SHADOW_SIZE_SCRIPT: &str = r###"({baseBytes, maxBytes}) => {
                    const encoder = new TextEncoder();
                    let total = baseBytes;
                    const add = (value, expansion = 1) => {
                        total += encoder.encode(value || "").byteLength * expansion;
                    };
                    const countRoot = (root) => {
                        add('<template shadowrootmode="open"></template>');
                        const stack = [];
                        for (const child of root.childNodes) stack.push(child);
                        while (stack.length && total <= maxBytes) {
                            const node = stack.pop();
                            if (node.nodeType === Node.TEXT_NODE) {
                                add(node.data, 6);
                            } else if (node.nodeType === Node.COMMENT_NODE) {
                                add(node.data, 6);
                                total += 7;
                            } else if (node.nodeType === Node.ELEMENT_NODE) {
                                add(node.tagName, 2);
                                total += 5;
                                for (const attribute of node.attributes) {
                                    add(attribute.name);
                                    add(attribute.value, 6);
                                    total += 4;
                                }
                                for (const child of node.childNodes) stack.push(child);
                                if (node.shadowRoot) countRoot(node.shadowRoot);
                            }
                        }
                    };
                    for (const element of document.querySelectorAll('*')) {
                        if (total > maxBytes) break;
                        if (element.shadowRoot) countRoot(element.shadowRoot);
                    }
                    return total;
                }"###;
