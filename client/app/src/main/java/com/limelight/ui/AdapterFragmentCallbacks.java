package com.limelight.ui;

import android.widget.AbsListView;

/**
 * Host activity callback supplying the grid layout resource and receiving the initialized
 * {@link AbsListView} from {@link AdapterFragment}.
 */
public interface AdapterFragmentCallbacks {
    int getAdapterFragmentLayoutId();
    void receiveAbsListView(AbsListView gridView);
}
