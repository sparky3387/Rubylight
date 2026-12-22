// All figures and MP4 links remain available without scripting.
const viewer = document.querySelector('#viewer');
const title = viewer.querySelector('strong');
const video = viewer.querySelector('video');
const still = viewer.querySelector('.still');

viewer.addEventListener('close', () => {
  still.replaceChildren();
  if (!video.hidden) {
    video.pause();
    video.removeAttribute('src');
    video.load();
    video.hidden = true;
  }
});

for (const link of document.querySelectorAll('[data-tour]')) {
  link.addEventListener('click', event => {
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || !viewer.showModal) return;
    event.preventDefault();
    title.textContent = link.dataset.tour + ' tour';
    video.src = link.href;
    video.hidden = false;
    viewer.showModal();
    video.play().catch(() => { /* Keep native controls available if autoplay is blocked. */ });
  });
}

for (const gallery of document.querySelectorAll('.gallery')) {
  const figures = [...gallery.querySelectorAll('figure')];
  const choices = document.createElement('div');
  choices.className = 'choices';
  const select = current => {
    figures.forEach((figure, i) => {
      figure.hidden = current !== i;
      choices.children[i].setAttribute('aria-pressed', String(current === i));
    });
  };
  figures.forEach((figure, i) => {
    const choice = document.createElement('button');
    choice.textContent = figure.dataset.label;
    choice.addEventListener('click', () => select(i));
    choices.append(choice);

    if (viewer.showModal) {
      const frame = figure.querySelector('.frame');
      const zoom = document.createElement('button');
      zoom.className = 'zoom';
      zoom.setAttribute('aria-label', 'Enlarge ' + figure.dataset.label);
      zoom.addEventListener('click', () => {
        title.textContent = figure.dataset.label;
        const copy = frame.cloneNode(true);
        copy.querySelector('button').remove();
        still.replaceChildren(copy);
        viewer.showModal();
      });
      frame.append(zoom);
    }
  });
  gallery.prepend(choices);
  select(0);
}
