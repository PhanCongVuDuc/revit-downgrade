import { render, screen } from '@testing-library/vue';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';

import BaseButton from './BaseButton.vue';

describe('BaseButton', () => {
  it('renders a primary button of type="button" by default without external design-system classes', () => {
    render(BaseButton, { slots: { default: 'Downgrade' } });
    const button = screen.getByRole('button', { name: 'Downgrade' });
    expect(button.tagName).toBe('BUTTON');
    expect(button).toHaveAttribute('type', 'button');
    expect(button).toHaveClass('base-button', 'is-primary');
    expect(button).not.toHaveClass('is-block');
    expect(button.className).not.toContain('sn-');
  });

  it.each([
    ['primary', 'is-primary'],
    ['ghost', 'is-ghost'],
    ['link', 'is-link'],
  ] as const)('applies standalone class %s -> %s', (variant, expectedClass) => {
    render(BaseButton, {
      props: { variant },
      slots: { default: 'Action' },
    });
    expect(screen.getByRole('button', { name: 'Action' })).toHaveClass('base-button', expectedClass);
  });

  it('supports block layout and explicit submit/reset button types', () => {
    const view = render(BaseButton, {
      props: { block: true, type: 'submit' },
      slots: { default: 'Send' },
    });
    const button = screen.getByRole('button', { name: 'Send' });
    expect(button).toHaveClass('is-block');
    expect(button).toHaveAttribute('type', 'submit');

    return view.rerender({ block: false, type: 'reset' }).then(() => {
      expect(button).not.toHaveClass('is-block');
      expect(button).toHaveAttribute('type', 'reset');
    });
  });

  it('forwards ARIA attributes to the underlying button element', () => {
    render(BaseButton, {
      attrs: { 'aria-expanded': 'true', 'aria-controls': 'dropped-elements' },
      props: { variant: 'link' },
      slots: { default: 'Show element IDs' },
    });
    const button = screen.getByRole('button', { name: 'Show element IDs' });
    expect(button).toHaveAttribute('aria-expanded', 'true');
    expect(button).toHaveAttribute('aria-controls', 'dropped-elements');
  });

  it('emits click when enabled and blocks mouse and keyboard clicks when disabled (UI-CONTROL-DISABLED)', async () => {
    const user = userEvent.setup();
    const onClick = vi.fn();

    const view = render(BaseButton, {
      attrs: { onClick },
      props: { disabled: false },
      slots: { default: 'Convert' },
    });
    const button = screen.getByRole('button', { name: 'Convert' });
    expect(button).toBeEnabled();

    await user.click(button);
    expect(onClick).toHaveBeenCalledTimes(1);

    onClick.mockClear();
    await view.rerender({ disabled: true });
    expect(button).toBeDisabled();

    await user.click(button);
    button.focus();
    await user.keyboard('{Enter} ');
    expect(onClick).not.toHaveBeenCalled();
  });
});
