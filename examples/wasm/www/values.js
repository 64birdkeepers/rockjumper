// Values as trees the page opens, members asked for by handle on first opening.
const Values = (() => {
  "use strict";
  const { element } = App;

  let membersOf = () => Promise.resolve([]);

  function label(value) {
    if (value.kind === "date" && value.time !== undefined) {
      const time = new Date(value.time);
      return Number.isNaN(time.getTime()) ? "Invalid Date" : time.toISOString();
    }
    return value.text;
  }

  function primitive(value, top) {
    const text = value.kind === "string" && !top ? JSON.stringify(value.text) : value.text;
    return element("span", { class: `value value-${value.kind}` }, text);
  }

  function openable(text, kind, load, name, nameClass) {
    const item = element("div", { class: "node openable" });
    const head = element("div", { class: "label" },
      name === undefined ? null : [element("span", { class: nameClass || "name" }, name), ": "],
      element("span", { class: `value value-${kind}` }, text));
    let list = null;
    head.addEventListener("click", async () => {
      if (list) {
        list.hidden = !list.hidden;
        item.classList.toggle("open", !list.hidden);
        return;
      }
      list = element("ul", { class: "tree" });
      item.append(list);
      item.classList.add("open");
      try {
        const members = await load();
        list.append(...members.map(member));
        if (members.length === 0) list.append(element("li", { class: "muted" }, "No properties"));
      } catch (error) {
        list.append(element("li", { class: "muted" }, String(error)));
      }
    });
    item.append(head);
    return item;
  }

  function member(each) {
    const nameClass = each.enumerable === false ? "name hidden-member" : "name";
    if (each.group) {
      const count = `${each.group.length} ${each.group.length === 1 ? "member" : "members"}`;
      return element("li", {}, openable(count, "object", () => Promise.resolve(each.group), each.name, nameClass));
    }
    if (each.accessor) {
      return element("li", { class: "node" },
        element("span", { class: nameClass }, each.name), ": ",
        element("span", { class: "muted", title: "A getter, not called" }, "(…)"));
    }
    const value = each.value;
    if (value.handle === undefined) {
      return element("li", { class: "node" }, element("span", { class: nameClass }, each.name), ": ", primitive(value, false));
    }
    return element("li", {}, openable(label(value), value.kind, () => membersOf(value.handle), each.name, nameClass));
  }

  return {
    // `top` shows a string as it is, as a console line's own value.
    render(value, top = false) {
      if (value.handle === undefined) return primitive(value, top);
      return openable(label(value), value.kind, () => membersOf(value.handle));
    },
    tree(members) {
      return element("ul", { class: "tree" }, members.map(member));
    },
    setMembers(load) {
      membersOf = load;
    },
  };
})();
