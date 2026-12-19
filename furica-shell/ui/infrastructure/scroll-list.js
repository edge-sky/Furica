// Keep the same row at the same screen position when rows above it change.
export function firstVisibleIndex(list, viewport = list) {
  const top = viewport.getBoundingClientRect().top;
  let low = 0, high = list.children.length;
  while (low < high) {
    const middle = Math.floor((low + high) / 2);
    if (list.children[middle].getBoundingClientRect().bottom <= top) low = middle + 1;
    else high = middle;
  }
  return low;
}

export function updateScrollList(list, update, followEnd = false, viewport = list) {
  const scroll = viewport.scrollTop;
  const atEnd = viewport.scrollHeight - viewport.clientHeight - scroll <= 40;
  const anchor = list.children[firstVisibleIndex(list, viewport)];
  const top = anchor?.getBoundingClientRect().top;
  update();
  if (followEnd && atEnd) viewport.scrollTop = viewport.scrollHeight;
  else if (anchor?.parentNode === list) viewport.scrollTop += anchor.getBoundingClientRect().top - top;
  else viewport.scrollTop = scroll;
}
