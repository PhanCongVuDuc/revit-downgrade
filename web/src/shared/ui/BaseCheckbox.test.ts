import { render, screen } from '@testing-library/vue';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { defineComponent, ref } from 'vue';

import BaseCheckbox from './BaseCheckbox.vue';

function renderTwoWay(initial = false, disabled = false) {
  const checked = ref(initial);
  const Host = defineComponent({
    components: { BaseCheckbox },
    setup() {
      return { checked, disabled };
    },
    template: `<BaseCheckbox v-model="checked" :disabled="disabled">I opened this file in Revit 2026</BaseCheckbox>`,
  });
  return { checked, view: render(Host) };
}

describe('BaseCheckbox', () => {
  it('associates slot label with a native checkbox input and reflects initial v-model state', () => {
    renderTwoWay(true);
    const box = screen.getByRole('checkbox', { name: 'I opened this file in Revit 2026' });
    expect(box.tagName).toBe('INPUT');
    expect(box).toHaveAttribute('type', 'checkbox');
    expect(box).toBeChecked();
  });

  it('toggles two-way v-model via mouse click and Space key', async () => {
    const user = userEvent.setup();
    const { checked } = renderTwoWay(false);
    const box = screen.getByRole('checkbox', { name: 'I opened this file in Revit 2026' });

    expect(box).not.toBeChecked();
    expect(checked.value).toBe(false);

    await user.click(box);
    expect(box).toBeChecked();
    expect(checked.value).toBe(true);

    box.focus();
    await user.keyboard(' ');
    expect(box).not.toBeChecked();
    expect(checked.value).toBe(false);
  });

  it('locks state and prevents update:modelValue via mouse and Space when disabled (UI-CONTROL-DISABLED)', async () => {
    const user = userEvent.setup();
    const view = render(BaseCheckbox, {
      props: { modelValue: false, disabled: true },
      slots: { default: 'Send conversion report' },
    });
    const box = screen.getByRole('checkbox', { name: 'Send conversion report' });
    expect(box).toBeDisabled();
    expect(box).not.toBeChecked();

    await user.click(box);
    box.focus();
    await user.keyboard(' ');

    expect(box).not.toBeChecked();
    expect(view.emitted('update:modelValue')).toBeUndefined();
  });
});
