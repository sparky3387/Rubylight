// Shared WebIDL Gamepad fake: attributes live on the prototype, not as own enumerable properties.

/** Mimics a browser WebIDL `Gamepad`: attributes live on the prototype, not as own enumerable properties. */
export class WebIdlGamepad {
  #index;
  #id;
  #mapping;
  #buttons;
  #axes;
  #vibrationActuator;
  constructor({
    index = 0,
    id = 'Xbox Wireless Controller (STANDARD GAMEPAD)',
    mapping = 'standard',
    pressed = [],
    axes = [0, 0, 0, 0],
    vibrationActuator = { playEffect() {}, reset() {} },
  } = {}) {
    this.#index = index;
    this.#id = id;
    this.#mapping = mapping;
    this.#buttons = Array.from({ length: 17 }, (_, i) => ({ pressed: pressed.includes(i), value: pressed.includes(i) ? 1 : 0 }));
    this.#axes = axes;
    this.#vibrationActuator = vibrationActuator;
  }
  get index() {
    return this.#index;
  }
  get id() {
    return this.#id;
  }
  get mapping() {
    return this.#mapping;
  }
  get buttons() {
    return this.#buttons;
  }
  get axes() {
    return this.#axes;
  }
  get vibrationActuator() {
    return this.#vibrationActuator;
  }
}
