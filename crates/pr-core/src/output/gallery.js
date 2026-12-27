(function () {
  "use strict";
  var box = document.getElementById("box");
  if (!box || typeof box.showModal !== "function") {
    return;
  }
  var links = document.querySelectorAll("figure a");
  var full = document.getElementById("full");
  var caption = document.getElementById("caption");
  var current = 0;
  var start = null;

  function show(index) {
    current = (index + links.length) % links.length;
    var link = links[current];
    var text = link.parentNode.querySelector("figcaption");
    full.src = link.getAttribute("href");
    full.alt = link.querySelector("img").alt;
    caption.textContent = text ? text.textContent : "";
  }

  Array.prototype.forEach.call(links, function (link, index) {
    link.addEventListener("click", function (event) {
      if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) {
        return;
      }
      event.preventDefault();
      show(index);
      box.showModal();
    });
  });

  document.getElementById("close").addEventListener("click", function () { box.close(); });
  document.getElementById("previous").addEventListener("click", function () { show(current - 1); });
  document.getElementById("next").addEventListener("click", function () { show(current + 1); });

  // Esc closes a modal dialog by itself.
  box.addEventListener("keydown", function (event) {
    if (event.key === "ArrowLeft") {
      event.preventDefault();
      show(current - 1);
    } else if (event.key === "ArrowRight") {
      event.preventDefault();
      show(current + 1);
    }
  });
  box.addEventListener("click", function (event) {
    if (event.target === box) {
      box.close();
    }
  });
  box.addEventListener("close", function () {
    full.removeAttribute("src");
    links[current].focus();
  });
  box.addEventListener("touchstart", function (event) {
    start = event.touches.length === 1 ? { x: event.touches[0].clientX, y: event.touches[0].clientY } : null;
  }, { passive: true });
  box.addEventListener("touchend", function (event) {
    if (!start) {
      return;
    }
    var x = event.changedTouches[0].clientX - start.x;
    var y = event.changedTouches[0].clientY - start.y;
    start = null;
    if (Math.abs(x) > 50 && Math.abs(x) > Math.abs(y)) {
      show(x < 0 ? current + 1 : current - 1);
    }
  }, { passive: true });
})();
